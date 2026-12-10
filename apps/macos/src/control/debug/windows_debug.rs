use super::{Args, AsyncApp, ControlError, Core, Entity, Value, display, json, off};
#[cfg(debug_assertions)]
use crate::control::agent::usable;
#[cfg(debug_assertions)]
use crate::mac::cg;
use crate::mac::windows;
#[cfg(debug_assertions)]
use crate::model::DisplayId;
use agent_screen_model::request::{Kind, RequestId};
use std::time::Duration;

pub(super) fn debug_hand_over(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = display(core, p, false, cx)?;
    // As the Give menu does, unless `gave` is false: a drag.
    let gave = p.bool("gave") != Some(false);
    let window = p
        .int("windowId")
        .and_then(|w| windows::find(w as u32))
        .ok_or_else(|| ControlError::not_found("no window with that id"))?;
    let shell = crate::ui::shell::current().ok_or_else(|| ControlError::failed("no UI"))?;
    shell
        .update(cx, |shell, cx| {
            shell.hand_over(window.target, Some(window.bounds), id, gave, cx)
        })
        .map_err(|e| ControlError::failed(e.to_string()))?;
    Ok(json!({}))
}

pub(super) async fn debug_answer_window(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = display(core, p, false, cx)?;
    let give = p.flag("give");
    for _ in 0..50 {
        let open = core.read_with(cx, |c, _| {
            c.displays
                .get(id)
                .is_some_and(|d| d.requests.is_open(Kind::Window))
        });
        if open {
            break;
        }
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;
    }
    let shell = crate::ui::shell::current().ok_or_else(|| ControlError::failed("no UI"))?;
    let answered = shell
        .update(cx, |shell, cx| {
            shell.answer_window(id, None, None, give, cx)
        })
        .map_err(|e| ControlError::failed(e.to_string()))?;
    Ok(json!({ "answered": answered }))
}

pub(super) fn debug_answer_help(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = display(core, p, false, cx)?;
    let answer = p.string("answer").unwrap_or_default();
    let text = p.string("text").unwrap_or_default();
    let via_notification = p.string("via").as_deref() == Some("notification");
    let request = p.int("requestId").map(|r| r as RequestId);
    let shell = crate::ui::shell::current().ok_or_else(|| ControlError::failed("no UI"))?;
    // Typed into the card's field, then Send: the card tells the
    // Shell, as a click does, so the Shell isn't updating here.
    if answer == "reply" && !via_notification {
        let card = shell
            .read_with(cx, |shell, _| shell.card_window())
            .map_err(|e| ControlError::failed(e.to_string()))?
            .ok_or_else(|| ControlError::failed("no Help Card"))?;
        let sent = card
            .update(cx, |card, window, cx| {
                card.debug_reply(id, &text, window, cx)
            })
            .map_err(|e| ControlError::failed(e.to_string()))?;
        return Ok(json!({ "answered": sent }));
    }
    let answered = shell
        .update(cx, |shell, cx| {
            shell.debug_answer_help(id, &answer, text, via_notification, request, cx)
        })
        .map_err(|e| ControlError::failed(e.to_string()))?
        .map_err(ControlError::invalid)?;
    Ok(json!({ "answered": answered }))
}

pub(super) async fn debug_take_back(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = display(core, p, false, cx)?;
    let target = p
        .int("windowId")
        .and_then(|w| windows::find(w as u32))
        .ok_or_else(|| ControlError::not_found("no window with that id"))?
        .target;
    let shell = crate::ui::shell::current().ok_or_else(|| ControlError::failed("no UI"))?;
    let left = shell
        .update(cx, |shell, cx| shell.take_back(target, id, cx))
        .map_err(|e| ControlError::failed(e.to_string()))?
        .await;
    cx.background_executor()
        .timer(Duration::from_millis(500))
        .await;
    Ok(json!({ "left": left }))
}

#[cfg(debug_assertions)]
pub(super) async fn debug_user_window(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = p.int("displayId").unwrap_or(0) as DisplayId;
    usable(core, connection, p, id, "debugUserWindow", cx)?;
    if !cg::window_display_role(id).accepts_window_request() {
        return Err(ControlError::invalid(
            "debugUserWindow needs this session's user stand-in stage (debugShow userStage)",
        ));
    }
    let window = p
        .int("windowId")
        .ok_or_else(|| ControlError::invalid("windowId is required"))? as u32;
    let here = off(cx, move || {
        windows::on_display(id)
            .iter()
            .any(|w| w.target.window_id == window)
    })
    .await;
    if !here {
        return Err(ControlError::not_found(
            "no window with that id on the stage",
        ));
    }
    // Only a window the claim file holds on the stage: AeroSpace
    // would take any other for the user's workspace.
    let claimed = off(cx, move || crate::mac::claims::claim_confirmed(window, id)).await;
    if !claimed {
        return Err(ControlError::failed(
            "the window's claim for the stage wasn't published",
        ));
    }
    core.update(cx, |c, _| {
        c.displays.forget_on(id, window);
        if let Some(d) = c.displays.get_mut(id) {
            d.user_made.insert(window);
        }
    });
    Ok(json!({}))
}

pub(super) async fn debug_activated(
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let pid = p.int("pid").unwrap_or(0) as i32;
    let shell = crate::ui::shell::current().ok_or_else(|| ControlError::failed("no UI"))?;
    let front = match (p.bool("user"), p.bool("observed")) {
        (_, Some(true)) => Some(off(cx, move || crate::mac::catch::activation_front(pid)).await),
        (Some(true), _) => Some(agent_screen_model::transit::Front::UserGesture { ms_ago: 0 }),
        (Some(false), _) => Some(agent_screen_model::transit::Front::Ours),
        _ => None,
    };
    if let Some(front) = front {
        let sent = shell
            .update(cx, |shell, cx| shell.transit_activated(pid, front, cx))
            .map_err(|e| ControlError::failed(e.to_string()))?;
        return Ok(json!({ "transit": sent, "front": format!("{front:?}") }));
    }
    let task = shell
        .update(cx, |shell, cx| shell.remind_where(pid, false, cx))
        .map_err(|e| ControlError::failed(e.to_string()))?;
    let reminded = task.await;
    let peek = shell
        .update(cx, |shell, cx| shell.reminder(cx))
        .ok()
        .flatten();
    Ok(json!({ "reminded": reminded, "peek": peek }))
}

pub(super) async fn debug_transit(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    if let Some(on) = p.bool("on") {
        let shell = crate::ui::shell::current().ok_or_else(|| ControlError::failed("no UI"))?;
        shell
            .update(cx, |shell, cx| shell.set_transit(on, cx))
            .map_err(|e| ControlError::failed(e.to_string()))?;
    }
    Ok(core.read_with(cx, |c, _| transit_state(c)))
}

/// What waits on the Transit Display, for `debugTransit` and `debugShow`.
pub(super) fn transit_state(c: &Core) -> Value {
    let transit = &c.displays.transit;
    let windows: Vec<Value> = transit
        .windows()
        .map(|w| {
            json!({
                "windowId": w.target.window_id,
                "pid": w.target.pid,
                "from": w.from_label,
                "home": w.home.as_ref().map(|h| json!({
                    "x": h.frame.x,
                    "y": h.frame.y,
                    "width": h.frame.width,
                    "height": h.frame.height,
                    "minimized": h.minimized,
                })),
            })
        })
        .collect();
    json!({
        "on": transit.enabled,
        "displayId": transit.display,
        "label": transit.display.map(|t| crate::ui::peek::label(c, t)),
        "windows": windows,
    })
}

pub(super) async fn debug_user_click(
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let at = (p.require("x")?, p.require("y")?);
    let shell = crate::ui::shell::current().ok_or_else(|| ControlError::failed("no UI"))?;
    let task = shell
        .update(cx, |shell, cx| shell.user_clicked(at, cx))
        .map_err(|e| ControlError::failed(e.to_string()))?;
    let reminded = task.await;
    let peek = shell
        .update(cx, |shell, cx| shell.reminder(cx))
        .ok()
        .flatten();
    Ok(json!({ "reminded": reminded, "peek": peek }))
}
