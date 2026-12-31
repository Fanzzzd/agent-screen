//! `hold_key`: a chord held down for a while, then released.

use super::super::Args;
use super::super::displays::lifetime::input_display;
use super::super::user_display::{
    direct_keyboard_target_pid, display_binding, live_user_display_guard, queued_direct_input,
};
use super::keyboard::{
    keys_allowed, keys_refused_known, keys_send, keys_turns, no_keyboard_target,
};
use super::{Acted, finished, going_out, note_sent, stopped_input};
use crate::control::server::ControlError;
use crate::control::server::cast;
use crate::core::Core;
use crate::keychord::{CLIPBOARD_IS_THE_USERS, writes_clipboard};
use crate::mac::cg;
use gpui::{AsyncApp, Entity};
use serde_json::json;
use std::time::Duration;

pub(in crate::control::agent) async fn hold_key(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Acted {
    let id = input_display(core, p, cx).await?;
    let super::super::wire::HoldKeyParams {
        keys,
        chord,
        seconds,
    } = super::super::wire::hold_key_params(p)?;
    let binding = display_binding(core, id, cx);
    if binding.kind == crate::model::DisplayKind::User {
        live_user_display_guard(core, &binding, cx)?;
        if !seconds.is_finite() || seconds <= 0.0 {
            return Err(ControlError::invalid(
                "duration must be between 1 ms and 10000 ms",
            ));
        }
        let raw_ms = cast::secs_to_ms(seconds);
        let duration_ms = agent_screen_model::direct_input::validate_hold_duration_ms(raw_ms)
            .map_err(ControlError::invalid)?;
        let target_pid = direct_keyboard_target_pid(cx).await?;
        return Ok(queued_direct_input(
            core,
            connection,
            &binding,
            p,
            format!("direct-hold-key:{id}:{keys}:{duration_ms}"),
            format!("Hold {keys} for {duration_ms} ms on the user's screen"),
            target_pid,
            agent_screen_model::input_queue::DirectAction::HoldKey {
                chord,
                duration_ms,
                label: keys,
            },
            cx,
        )
        .await);
    }
    if writes_clipboard(chord) {
        return Err(ControlError::invalid(CLIPBOARD_IS_THE_USERS));
    }
    let held = Duration::from_secs_f64(seconds.clamp(0.05, 10.0));
    let forwarder = core.update(cx, |c, _| c.forwarder(id));
    let within = cg::display_bounds(id);
    // The app's turn from the press to the release (ADR 0030).
    let _turns = keys_turns(core, id, &forwarder, within, "the held keys", cx).await?;
    let what = keys_send(&[chord]);
    let _going = going_out(core, id, what, cx);
    let mut pressed = None;
    for attempt in 0..2 {
        let post_gate = match keys_allowed(core, id, &forwarder, within, cx).await {
            Ok(post_gate) => post_gate,
            Err(e) => {
                forwarder.keys_done().await;
                return Err(e);
            }
        };
        if let Some(held) = forwarder.hold_chord(chord, within, post_gate).await {
            pressed = Some(held);
            break;
        }
        let e = if forwarder.agent_stopped() {
            Some(stopped_input(id, "the held keys", false))
        } else if let Some(known) = keys_refused_known(core, &forwarder, id, cx).await {
            Some(known)
        } else if attempt == 0 {
            None
        } else {
            Some(match keys_allowed(core, id, &forwarder, within, cx).await {
                Err(e) => e,
                Ok(_) => ControlError::failed(
                    "the target app kept coming to the front before the held keys could start. Nothing was sent. Retry once focus settles.",
                ),
            })
        };
        if let Some(e) = e {
            forwarder.keys_done().await;
            return Err(e);
        }
    }
    let Some(pressed) = pressed else {
        forwarder.keys_done().await;
        return Err(no_keyboard_target());
    };
    note_sent(core, id, &Ok(()), what, None, cx);
    // Let go at once if the user takes over: their keys would come
    // out with the agent's modifier held.
    let until = std::time::Instant::now() + held;
    while std::time::Instant::now() < until && !forwarder.agent_stopped() {
        cx.background_executor()
            .timer(Duration::from_millis(50).min(until - std::time::Instant::now()))
            .await;
    }
    // Released where it was pressed, wherever keys go now.
    let released = pressed.release().await;
    note_sent(core, id, &Ok(()), what, None, cx);
    forwarder.keys_done().await;
    if !released {
        return Err(ControlError::failed(format!(
            "{keys} went down, but display {id}'s input stopped before the release went out, so the app may still take the keys as held. Take a screenshot, then press them once to let go."
        ))
        .with_sent(true));
    }
    if forwarder.agent_stopped() {
        return Err(ControlError::takeover(format!(
            "the user took over display {id}, so the keys were released early. Call wait_for_control to wait until they hand it back."
        )));
    }
    Ok(finished(id, Ok(json!({}))))
}
