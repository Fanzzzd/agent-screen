//! `useDisplay` with `phone`: attaching an Agent Session to a connected
//! phone (ADR 0033).

use super::lookup::{phones_json, session_key, still_held, with_phones};
use super::{capture_frame, prepares_on_capture, push_decoded_frame_to_ui};
use crate::control::agent::Args;
use crate::control::server::ControlError;
use crate::control::{off, turn};
use crate::core::Core;
use crate::model::{DisplayId, DisplayKind, Owner};
use crate::phone;
use agent_screen_model::access;
use agent_screen_model::phone::{
    AccessDecision, FirstShotFailure, PhoneInfo, decide_access, first_shot_failure, owner_matches,
};
use base64::Engine;
use futures::FutureExt;
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};
use std::time::Duration;

/// What the agent sent with `useDisplay`, beyond the phone selector.
struct UseArgs {
    caller_key: String,
    user_instruction: Option<String>,
    purpose: Option<String>,
    expect_secs: Option<u64>,
    reason: Option<String>,
    timeout_secs: f64,
}

/// Where the attach landed: the display handle, the attachment generation,
/// and whether the caller already held the phone.
#[derive(Clone, Copy)]
struct Attached {
    handle: DisplayId,
    attachment_id: u64,
    already_mine: bool,
}

fn mine(owner: &Owner, caller_key: &str, connection: u64) -> bool {
    owner_matches(&owner.session_key, owner.connection, caller_key, connection)
}

/// `useDisplay` with `phone`: attach the calling Agent Session to a
/// connected phone, honoring Autonomy Mode, Kept phones and ownership
/// (ADR 0033), and answer with its display handle and a first screenshot.
pub(crate) async fn use_phone(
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

    let owner = Owner {
        session_key: caller_key.clone(),
        client: p
            .string("client")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Agent".into()),
        title: p
            .string("title")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Phone".into()),
        connection,
    };
    let args = use_args(caller_key, p)?;

    let target: PhoneInfo = core
        .read_with(cx, |c, _| {
            let ordered = c.phones.ordered();
            agent_screen_model::phone::choose(&ordered, &selector, |p| {
                p.owner
                    .as_ref()
                    .is_some_and(|o| mine(o, &args.caller_key, connection))
            })
            .map(|p| p.info.clone())
        })
        .map_err(|message| with_phones(ControlError::not_found(message), &phones))?;

    // On iOS 27+ CoreDevice, a paired Developer Mode phone prepares lazily inside
    // `capture()` (45 s bound) so `use_display` succeeds with zero prior clicks
    // and returns `PhoneError::NeedsSetup` with the stage text if preparation fails.
    if !target.available && !prepares_on_capture(&target) {
        return Err(ControlError::failed(
            target
                .status_note
                .clone()
                .unwrap_or_else(|| format!("{} is not ready for control", target.name)),
        ));
    }

    let attached = attach(core, &target, &owner, &args, cx).await?;
    first_shot(core, &target, attached, &args.caller_key, connection, cx).await
}

fn use_args(caller_key: String, p: &Args<'_>) -> Result<UseArgs, ControlError> {
    // The user's words as the agent relayed them replace the confirmation
    // click (ADR 0033), checked like every other user_instruction.
    let user_instruction = p
        .string("userInstruction")
        .map(|w| access::user_instruction(&w))
        .transpose()
        .map_err(ControlError::invalid)?;
    let purpose = turn::purpose_arg(p.0)?;
    let expect_secs = turn::expect_seconds_arg(p.0)?;
    let reason = p
        .string("reason")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| purpose.clone());
    Ok(UseArgs {
        caller_key,
        user_instruction,
        purpose,
        expect_secs,
        reason,
        timeout_secs: p.number("timeoutSeconds").unwrap_or(60.0).clamp(5.0, 300.0),
    })
}

/// Attach `owner` to `target`, asking the user first when Autonomy Mode,
/// a Kept phone or another holder calls for it.
async fn attach(
    core: &Entity<Core>,
    target: &PhoneInfo,
    owner: &Owner,
    args: &UseArgs,
    cx: &mut AsyncApp,
) -> Result<Attached, ControlError> {
    let (caller_key, connection) = (args.caller_key.as_str(), owner.connection);
    loop {
        let (already_mine, kept, held_by_other) = core.read_with(cx, |c, _| {
            let holder = c.phones.get(&target.id).and_then(|p| p.owner.as_ref());
            let already_mine = holder.is_some_and(|o| mine(o, caller_key, connection));
            let held = holder
                .filter(|o| !mine(o, caller_key, connection))
                .map(|o| o.client.clone());
            (already_mine, c.phones.kept.contains(&target.id), held)
        });

        let had_other = held_by_other.is_some();
        let user_approved = if already_mine {
            false
        } else {
            ask_access(core, target, owner, args, kept, held_by_other, cx).await?
        };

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
                let holder = c.phones.get(&target.id).and_then(|p| p.owner.as_ref());
                let now_mine = holder.is_some_and(|o| mine(o, caller_key, connection));
                let now_other = holder.is_some_and(|o| !mine(o, caller_key, connection));
                let now_kept = c.phones.kept.contains(&target.id);
                if !now_mine && ((now_other && !had_other) || (now_kept && !kept)) {
                    return Err(());
                }
            }
            let r = c
                .phones
                .attach(&target.id, owner.clone(), args.user_instruction.clone());
            if r.is_ok() {
                c.phones
                    .set_intent(&target.id, args.purpose.clone(), args.expect_secs);
            }
            cx.notify();
            Ok(r.map(|attachment_id| (c.phones.handle(&target.id), attachment_id)))
        });
        if let Ok(res) = attached {
            let (handle, attachment_id) = res.map_err(ControlError::failed)?;
            return Ok(Attached {
                handle,
                attachment_id,
                already_mine,
            });
        }
    }
}

/// Decide access for a caller that doesn't hold the phone yet, showing the
/// approval card when the decision asks the user. Returns whether the user
/// approved on the card.
async fn ask_access(
    core: &Entity<Core>,
    target: &PhoneInfo,
    owner: &Owner,
    args: &UseArgs,
    kept: bool,
    held_by_other: Option<String>,
    cx: &mut AsyncApp,
) -> Result<bool, ControlError> {
    let mode = crate::autonomy::mode();
    let at_rest = off(cx, || crate::mac::activity::hands().at_rest().is_ok()).await;
    let decision = decide_access(
        mode,
        kept,
        held_by_other,
        args.user_instruction.is_some(),
        target.is_physical,
        at_rest,
    );
    if let (AccessDecision::Allow, Some(words)) = (&decision, &args.user_instruction) {
        log::info!(
            "phone {}: {} takes it on the user's words as the agent relayed them: {words:?}",
            target.id,
            owner.client
        );
    }
    let AccessDecision::AskUser { kept_note, held_by } = decision else {
        return Ok(false);
    };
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
            args.reason.clone(),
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
        .timer(Duration::from_secs_f64(args.timeout_secs));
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
    Ok(true)
}

/// A first screenshot, so the agent sees the screen and Peek and the
/// Viewer have a frame, in the reply `useDisplay` gives.
async fn first_shot(
    core: &Entity<Core>,
    target: &PhoneInfo,
    attached: Attached,
    caller_key: &str,
    connection: u64,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let Attached {
        handle,
        attachment_id,
        already_mine,
    } = attached;
    let target_clone = target.clone();
    let shot = off(cx, move || capture_frame(&target_clone)).await;
    // Re-verify the phone is still on the exact same attachment generation
    // after the async capture; a detach (even followed by a same-session
    // reattach) or ownership change mid-capture must not return a stale
    // attachment reply or overwrite the newer attachment's screen size.
    still_held(
        core,
        handle,
        &target.id,
        caller_key,
        connection,
        attachment_id,
        cx,
    )?;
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
                if prepares_on_capture(target)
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
                push_decoded_frame_to_ui(&target.id, pb, cx);
            }
        }
        Err(err) => {
            // The capture is the attach's live check (#452): discovery may
            // call a phone ready whose USB connection died since.
            let lost = phone::not_ready_note(target);
            match first_shot_failure(
                target.available,
                prepares_on_capture(target),
                lost.is_some(),
                already_mine,
            ) {
                FirstShotFailure::Report => out["screenshotError"] = json!(err),
                FirstShotFailure::Refuse {
                    detach,
                    unavailable,
                } => {
                    core.update(cx, |c, cx| {
                        if detach {
                            c.disconnect_phone(&target.id, false, cx);
                        }
                        if unavailable
                            && let Some(note) = &lost
                            && c.phones.mark_unavailable(&target.id, note)
                        {
                            cx.notify();
                        }
                    });
                    return Err(match lost.filter(|_| unavailable) {
                        Some(note) => with_phones(
                            ControlError::failed(format!(
                                "{} is no longer ready, so it was not attached: {note} ({err}). Reconnect or unlock it, then call use_display again.",
                                target.name
                            )),
                            &phones_json(core, cx),
                        ),
                        None => ControlError::failed(err),
                    });
                }
            }
        }
    }
    Ok(out)
}
