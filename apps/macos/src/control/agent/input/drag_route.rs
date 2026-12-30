//! Background drag routing through a private DevTools pipe.

use super::super::{Args, reply};
use super::keyboard::forwarder_stopped;
use super::popups::{Aimed, aimed_at};
use super::show_pointer;
use crate::control::off;
use crate::control::server::{ControlError, Reply};
use crate::core::Core;
use crate::mac::devtools;
use crate::mac::devtools::Route;
use crate::model::DisplayId;
use gpui::{AsyncApp, Entity};
use serde_json::json;
use std::time::Duration;

/// How a drag starting at a global point goes out (ADR 0010).
pub(in crate::control::agent) async fn web_route(at: (f64, f64), cx: &mut AsyncApp) -> Route {
    off(cx, move || {
        devtools::route(crate::mac::input::window_at(at), at)
    })
    .await
}

pub(in crate::control::agent) fn unmapped(why: &str) -> ControlError {
    ControlError::failed(format!(
        "the app shows a web page there, but Agent Screen couldn't tell which of its pages is under the point ({why}), so nothing was sent. Take a screenshot and try again."
    ))
}

pub(in crate::control::agent) fn modifier_bits(m: crate::keychord::Modifiers) -> i64 {
    agent_screen_model::devtools::modifier_bits(m.alt, m.control, m.command, m.shift)
}

/// `left_click_drag` in a web page, through the app's DevTools pipe: a press,
/// a hold, 20 even steps and a pause before the release, as a posted drag
/// has. Nothing reaches WindowServer, so the session's button state and
/// the user's pointer stay theirs.
pub(in crate::control::agent) async fn pipe_drag(
    core: &Entity<Core>,
    id: DisplayId,
    page: devtools::Page,
    (from, to): ((f64, f64), (f64, f64)),
    modifiers: crate::keychord::Modifiers,
    (aim, p): (Option<Aimed>, &Args<'_>),
    cx: &mut AsyncApp,
) -> Reply {
    if forwarder_stopped(core, id, cx) {
        return Err(ControlError::takeover(format!(
            "the user took over display {id}, so the drag was not sent. Call wait_for_control to wait until they hand it back."
        )));
    }
    // Keys go to the window dragged in, as after a posted drag.
    show_pointer(core, id, from, true, cx)
        .focus(page.window())
        .await;
    aimed_at(id, p, aim, from, cx).await?;
    let bits = modifier_bits(modifiers);
    let mut drag = off(cx, move || devtools::Drag::press(page, from, bits))
        .await
        .map_err(|e| ControlError::failed(format!("the press didn't reach the page: {e}")))?;
    cx.background_executor()
        .timer(Duration::from_millis(100))
        .await;
    for at in agent_screen_model::devtools::path(from, to, 20) {
        if forwarder_stopped(core, id, cx) {
            let at = drag.at();
            off(cx, move || drag.cancel()).await;
            show_pointer(core, id, at, false, cx);
            return Err(ControlError::takeover(format!(
                "the user took over display {id} during the drag, which let go short of its target and dropped nothing. Call wait_for_control to wait until they hand it back."
            )));
        }
        let (back, moved) = off(cx, move || {
            let moved = drag.move_to(at);
            (drag, moved)
        })
        .await;
        drag = back;
        if let Err(e) = moved {
            off(cx, move || drag.cancel()).await;
            return Err(ControlError::failed(format!(
                "the drag stopped partway, as a move didn't reach the page: {e}"
            )));
        }
        show_pointer(core, id, at, false, cx);
        cx.background_executor()
            .timer(Duration::from_millis(16))
            .await;
    }
    cx.background_executor()
        .timer(Duration::from_millis(100))
        .await;
    off(cx, move || drag.release(to))
        .await
        .map_err(|e| ControlError::failed(format!("the release didn't reach the page: {e}")))?;
    show_pointer(core, id, to, false, cx);
    reply(json!({ "route": "devtools" }))
}
