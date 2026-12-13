//! Queues gestures that need the user’s pointer.

use super::super::displays::lifetime::ended_during_lifetime_in;
use super::super::input::drag_route::modifier_bits;
use super::super::input::popups::{Aimed, aimed_at, forget_shown, popup_closed};
use super::super::input::show_pointer;
use super::super::{Args, reply};
use super::{input_queue_action_as, interrupted_note, mode_note, resolve_queue_intent};
use crate::control::off;
use crate::control::server::{ControlError, Reply};
use crate::core::Core;
use crate::mac::input::Button;
use crate::mac::{app, cg, windows};
use crate::model::{DEFAULT_SIZE, DisplayId, Rect, WindowTarget, shot_scale};
use agent_screen_model::real_click;
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};

#[expect(
    clippy::too_many_arguments,
    reason = "queued drag threads display, session, target endpoints, and gesture parameters"
)]
pub(in crate::control::agent) async fn queued_drag(
    core: &Entity<Core>,
    connection: u64,
    id: DisplayId,
    path: ((f64, f64), Option<(f64, f64)>),
    modifiers: crate::keychord::Modifiers,
    why: &str,
    aimed: (Option<Aimed>, &Args<'_>),
    cx: &mut AsyncApp,
) -> Reply {
    let (from, to) = path;
    // A press aimed at a pop-up asks for the user's pointer only while
    // the pop-up is at its point, and the loan presses only then (#348).
    let (aim, p) = aimed;
    aimed_at(id, p, aim, from, cx).await?;
    let (target, frame, from_pid) = off(cx, move || crate::mac::input::real_drag_window_at(from))
        .await
        .ok_or_else(|| ControlError::not_found("no window at the drag's start"))?;
    // The window under the end may be another window of the display, as
    // when a file goes from Finder onto a web page (ADR 0013, "Drags
    // between windows").
    let (drop, drop_frame, to_pid) = match to {
        Some(to) => off(cx, move || crate::mac::input::real_drag_window_at(to))
            .await
            .ok_or_else(|| ControlError::not_found("no window at the drag's end"))?,
        None => (target, frame, from_pid),
    };
    let area = cg::display_bounds(id);
    let point = |p: (f64, f64)| {
        (
            crate::num::round_i64(p.0 - area.x),
            crate::num::round_i64(p.1 - area.y),
        )
    };
    let reason = match to {
        Some(to) => format!(
            "Drag from {:?} to {:?} on this display",
            point(from),
            point(to)
        ),
        None => format!("Begin dragging at {:?} on this display", point(from)),
    };
    // A press held across calls would keep the user's button down while the
    // agent thinks, so only a whole drag runs; a press only asks.
    let plan = to.map(|to| agent_screen_model::input_queue::Drag {
        target,
        frame,
        drop,
        drop_frame,
        from_pid,
        to_pid,
        area,
        from,
        to,
        flags: crate::mac::input::flags(modifiers).0,
        aim: aim.map(|aim| aim.window),
    });
    let operation = format!(
        "drag:{}:{from:?}:{to:?}:{}",
        target.window_id,
        modifier_bits(modifiers)
    );
    let purpose = crate::control::turn::purpose_arg(p.0)?;
    let expect_secs = crate::control::turn::expect_seconds_arg(p.0)?;
    let owner = core
        .read_with(cx, |c, _| c.input_queue.owner(id, connection))
        .map_err(ControlError::invalid)?;
    let request = core
        .update(cx, |c, cx| {
            let req = c.input_queue.submit(
                owner.clone(),
                operation,
                reason,
                plan.map(agent_screen_model::input_queue::Plan::Drag),
            )?;
            let (eff_purpose, eff_expect) =
                resolve_queue_intent(c, id, purpose.as_deref(), expect_secs);
            if eff_purpose.is_some() || eff_expect.is_some() {
                c.input_queue
                    .set_intent(&owner, req, eff_purpose.as_deref(), eff_expect);
            }
            cx.notify();
            Ok::<_, String>(req)
        })
        .map_err(ControlError::invalid)?;
    let params = json!({ "displayId": id, "action": "wait", "requestId": request, "timeout": 60 });
    let state = input_queue_action_as(
        core,
        connection,
        &Args(params.as_object().expect("queue params")),
        true,
        cx,
    )
    .await?;
    let r = &state["requests"][0];
    match r["state"].as_str() {
        Some("completed") => {
            show_pointer(core, id, to.unwrap_or(from), false, cx);
            reply(json!({
                "route": "real_input",
                "requestId": request,
                "timing": r["timing"],
                "note": "The drag ran with the user's pointer, which stays on this display until the approval ends. Call input_queue done when you need no more drags with it: the pointer and the user's front app then come back at once, instead of 30 s after your last drag.",
            }))
        }
        // The pop-up at its start closed while the drag waited: nothing
        // was pressed.
        Some("stopped")
            if r["failure"].as_str() == Some(agent_screen_model::open_menu::AIM_GONE) =>
        {
            forget_shown(id);
            Err(popup_closed(id, p))
        }
        Some("stopped") if r["stopReason"] != "Replaced" && r["stopReason"] != "Withdrawn" => {
            Err(ControlError::failed(format!(
                "The drag with the user's pointer stopped partway ({}{}); the button was let go. Take a screenshot before retrying.{} Input queue status: {state}",
                r["stopReason"].as_str().unwrap_or("stopped"),
                r["failure"]
                    .as_str()
                    .map(|f| format!(": {f}"))
                    .unwrap_or_default(),
                interrupted_note(&state),
            )))
        }
        _ => Err(ControlError::input_pending(
            format!(
                "{why} No drag or press was sent. Input queue status: {state}. {}{}",
                mode_note(&state),
                if plan.is_some() {
                    "The drag runs with the user's pointer once they allow it and while your call waits: retry the same drag with real_input to wait again, or use input_queue to inspect or withdraw it."
                } else {
                    "A press held across calls can't use the user's pointer. Once they allow it, use left_click_drag with real_input for the whole drag."
                }
            ),
            state.get("queue").and_then(Value::as_array).cloned(),
        )),
    }
}

pub(in crate::control::agent) fn real_click_button(button: Button) -> real_click::Button {
    match button {
        Button::Left => real_click::Button::Left,
        Button::Right => real_click::Button::Right,
        Button::Middle => real_click::Button::Middle,
    }
}

/// A click with the user's real pointer, once they allow it (ADR 0013,
/// "Clicks"). The agent asks after a background click visibly had no
/// effect; nothing goes out on the background route while the request is
/// outstanding, so the click never runs twice.
#[expect(
    clippy::too_many_arguments,
    reason = "queued click threads display, session, window target, and click parameters"
)]
pub(in crate::control::agent) async fn queued_click(
    core: &Entity<Core>,
    connection: u64,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    at: (f64, f64),
    click: real_click::Click,
    modifiers: crate::keychord::Modifiers,
    aim: Option<Aimed>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Reply {
    // A click aimed at a pop-up asks for the user's pointer only while the
    // pop-up is at its point, and the loan clicks only then (#348).
    aimed_at(id, p, aim, at, cx).await?;
    let plan = click_plan(id, at, click, modifiers, aim, cx).await?;
    let area = plan.area;
    let target = plan.target;
    let (x, y) = real_click::display_point(at, area);
    let verb = match click.verb() {
        real_click::Verb::Click => "Click",
        real_click::Verb::DoubleClick => "Double-click",
        real_click::Verb::TripleClick => "Triple-click",
        real_click::Verb::RightClick => "Right-click",
        real_click::Verb::MiddleClick => "Middle-click",
    };
    let reason = format!(
        "{verb} at ({x}, {y}) in {} with the user's pointer",
        plan.app
    );
    let operation = real_click::operation(target.window_id, at, click, modifier_bits(modifiers));
    let token = operation.clone();
    let purpose = crate::control::turn::purpose_arg(p.0)?;
    let expect_secs = crate::control::turn::expect_seconds_arg(p.0)?;
    let (owner, request) = core.update(cx, |c, cx| {
        if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
            return Err(ended_during_lifetime_in(c, id, initial));
        }
        let owner = c
            .input_queue
            .owner(id, connection)
            .map_err(ControlError::invalid)?;
        let plan = agent_screen_model::input_queue::Click {
            asked_ms: c.input_queue.now(),
            ..plan
        };
        let request = c
            .input_queue
            .submit(
                owner.clone(),
                operation,
                reason,
                Some(agent_screen_model::input_queue::Plan::Click(plan)),
            )
            .map_err(ControlError::invalid)?;
        let (eff_purpose, eff_expect) =
            resolve_queue_intent(c, id, purpose.as_deref(), expect_secs);
        if eff_purpose.is_some() || eff_expect.is_some() {
            c.input_queue
                .set_intent(&owner, request, eff_purpose.as_deref(), eff_expect);
        }
        cx.notify();
        Ok((owner, request))
    })?;
    let params = json!({ "displayId": id, "action": "wait", "requestId": request, "timeout": 60 });
    let state = input_queue_action_as(
        core,
        connection,
        &Args(params.as_object().expect("queue params")),
        true,
        cx,
    )
    .await?;
    let r = &state["requests"][0];
    let ran = click_ran(r, &state, verb, (x, y))?;
    // The session is done with the user's pointer unless it has more
    // waiting: the approval ends and their pointer and app come back.
    let changed = r["failure"].as_str() == Some(real_click::CONTENT_CHANGED);
    let (waited, refusals, popup) = core.update(cx, |c, cx| {
        let asked = match c.input_queue.plan(request) {
            Some(agent_screen_model::input_queue::Plan::Click(click)) => click.asked_ms,
            _ => c.input_queue.now(),
        };
        let waited = real_click::waited_seconds(asked, c.input_queue.now());
        let refusals = c
            .input_queue
            .content_changed(&owner, changed.then_some(token.as_str()));
        // Read before the request is forgotten.
        let popup = c.input_queue.popup_of(request);
        c.input_queue.loan_done(&owner, request);
        cx.notify();
        (waited, refusals, popup)
    });
    if ran {
        show_pointer(core, id, at, true, cx);
        let mut out = json!({
            "windowId": target.window_id,
            "route": "real_input",
            "requestId": request,
            "waitedSeconds": waited,
            "timing": r["timing"],
        });
        // The pop-up the click opened, in screenshot pixels, and whether
        // its app stays in front for the next action (ADR 0028).
        if let Some((popup, held)) = popup {
            describe_popup(core, id, popup, held, &mut out, cx);
        }
        return reply(out);
    }
    if changed && refusals >= 2 {
        return Err(ControlError::failed(format!(
            "Nothing was clicked: what is under ({x}, {y}) changed again while the request waited, {waited} s this time, so that area keeps changing, as a video or an animation does. Asking again would likely end the same way, and asks the user again. Use act_on_element on the element there instead, or call request_help."
        )));
    }
    // The pop-up closed while the click waited: nothing was pressed.
    if r["failure"].as_str() == Some(agent_screen_model::open_menu::AIM_GONE) {
        forget_shown(id);
        return Err(popup_closed(id, p));
    }
    if changed {
        return Err(ControlError::failed(format!(
            "Nothing was clicked: what is under ({x}, {y}) looks different from when you asked, {waited} s ago, so the click could land on something else, such as another row of a list that reordered. Take a new screenshot, find the target again, and ask again with real_input."
        )));
    }
    Err(ControlError::failed(format!(
        "The {} with the user's pointer stopped ({}{}); every button it pressed was let go. Take a screenshot before retrying. Input queue status: {state}",
        verb.to_lowercase(),
        r["stopReason"].as_str().unwrap_or("stopped"),
        r["failure"]
            .as_str()
            .map(|f| format!(": {f}"))
            .unwrap_or_default(),
    )))
}

/// Whether the click ran, once the wait for the user's pointer is over: a
/// click still waiting, or stopped before it ran, is an error.
fn click_ran(
    r: &Value,
    state: &Value,
    verb: &str,
    (x, y): (impl std::fmt::Display, impl std::fmt::Display),
) -> Result<bool, ControlError> {
    Ok(match r["state"].as_str() {
        Some("completed") => true,
        Some("stopped") if r["stopReason"] != "Replaced" && r["stopReason"] != "Withdrawn" => false,
        state_now => {
            let next = if state_now == Some("declined") {
                "The user declined: the same click again returns this answer. Use another way, such as act_on_element, or call request_help."
            } else {
                "The click runs with the user's pointer once they allow it and while your call waits: make the same click with real_input again to wait again, or use input_queue to inspect or withdraw it."
            };
            return Err(ControlError::input_pending(
                format!(
                    "The {} at ({x}, {y}) waits for the user to allow their pointer. No click was sent, not on the background route either. Input queue status: {state}. {}{next}",
                    verb.to_lowercase(),
                    mode_note(state),
                ),
                state.get("queue").and_then(Value::as_array).cloned(),
            ));
        }
    })
}

/// What a real click at `at` would hit on the display, and what to compare
/// just before the loan clicks.
async fn click_plan(
    id: DisplayId,
    at: (f64, f64),
    click: real_click::Click,
    modifiers: crate::keychord::Modifiers,
    aim: Option<Aimed>,
    cx: &mut AsyncApp,
) -> Result<agent_screen_model::input_queue::Click, ControlError> {
    let area = cg::display_bounds(id);
    let (x, y) = real_click::display_point(at, area);
    let hit = off(cx, move || {
        let on_disp = windows::on_display(id);
        let targets: Vec<WindowTarget> = on_disp.iter().map(|w| w.target).collect();
        let hit = crate::mac::input::real_click_at(at, &targets)?;
        let window = on_disp.into_iter().find(|w| w.target == hit.window)?;
        let frame = window.bounds.offset(area.x, area.y);
        Some((hit, frame, window.app, window.title))
    })
    .await;
    let Some((hit, frame, app, title)) = hit else {
        return Err(ControlError::not_found(format!(
            "no window of yours at ({x}, {y}) on display {id}, so no click was asked for"
        )));
    };
    let target = hit.window;
    let hit_frame = hit.menu.map_or(frame, |(_, mf)| mf);
    if !real_click::contained(at, area, hit_frame) {
        return Err(ControlError::invalid(
            "the window under that point reaches past your Agent Display, so its click can't use the user's pointer",
        ));
    }
    let ax_pid = hit.ax_pid;
    // What the agent aimed at, to compare just before the loan clicks: a
    // list can reorder while the user decides.
    let (region, look, element) = off(cx, move || {
        // Chromium and Electron publish their pages' elements only once
        // asked.
        if hit.menu.is_none() {
            crate::mac::ax::ensure_web_tree(target);
        }
        let (element, framed) =
            crate::mac::ax::target_at(ax_pid, at, std::time::Duration::from_secs(1), true);
        let region = real_click::look_region(at, area, hit_frame, framed);
        (region, crate::mac::screenshot::samples(id, region), element)
    })
    .await;
    log::info!(
        "input queue: a real click at ({x}, {y}) will compare element {element:?} and region {region:?}"
    );
    let look = look.map_err(|why| {
        ControlError::failed(format!(
            "Agent Screen could not capture what is under ({x}, {y}) to check it before the click ({why}). No click was asked for or sent; try again."
        ))
    })?;
    let app = if app.is_empty() {
        off(cx, move || app::name(target.pid))
            .await
            .unwrap_or_else(|| "the app".into())
    } else {
        app
    };
    Ok(agent_screen_model::input_queue::Click {
        target,
        frame,
        menu: hit.menu,
        ax_pid,
        area,
        at,
        click,
        flags: crate::mac::input::flags(modifiers).0,
        app,
        title: real_click::short_title(&title, 40),
        region,
        look,
        element: element.map(Box::new),
        asked_ms: 0,
        aim: aim.map(|aim| aim.window),
    })
}

/// The pop-up a real click opened, in screenshot pixels, and whether its
/// app stays in front for the next action (ADR 0028).
fn describe_popup(
    core: &Entity<Core>,
    id: DisplayId,
    popup: agent_screen_model::popup_hold::Transient,
    held: bool,
    out: &mut Value,
    cx: &mut AsyncApp,
) {
    let size = core
        .read_with(cx, |c, _| c.displays.get(id).map(|d| (d.width, d.height)))
        .unwrap_or(DEFAULT_SIZE);
    let scale = shot_scale(size);
    let area: Rect = cg::display_bounds(id);
    let frame = [
        crate::num::round_i64((popup.bounds.x - area.x) * scale),
        crate::num::round_i64((popup.bounds.y - area.y) * scale),
        crate::num::round_i64(popup.bounds.width * scale),
        crate::num::round_i64(popup.bounds.height * scale),
    ];
    out["popup"] = json!({
        "windowId": popup.window,
        "frame": { "x": frame[0], "y": frame[1], "width": frame[2], "height": frame[3] },
        "held": held,
    });
    let [x, y, w, h] = frame;
    let named = format!(
        "The click opened a pop-up: window {}, at ({x}, {y}), {w}×{h}.",
        popup.window
    );
    out["note"] = json!(if held {
        format!(
            "{named} Agent Screen keeps its app in front, with the user's front app waiting behind it, until your next click, scroll, drag or element action on this display has run, the pop-up closes, the user touches the mouse or keyboard, or {} s pass. Choose in the pop-up now with a normal click. If the click focused a field, as a search box, type into it first with key and type: they keep the app in front and restart the {} s, so its results can show. Return, Escape and Tab end the hold unless a pop-up is still open after them. Use real_input again only for a click that opens a further pop-up.",
            agent_screen_model::popup_hold::POPUP_HOLD_CAP_MS / 1000,
            agent_screen_model::popup_hold::POPUP_HOLD_CAP_MS / 1000
        )
    } else {
        // A grant the user opened, or one their touch ended: the
        // front app is back, which closes such a pop-up.
        format!(
            "{named} The approval ended with the click and the user's front app came back, and an app that shows its pop-ups only while in front closes them then: check the screenshot before you click in it. Agent Screen keeps such a pop-up open for your next action only in the Auto and YOLO Autonomy Modes."
        )
    });
}

/// The Input Queue's token for a real click on a menu item: the same press
/// made again finds its request.
pub(in crate::control::agent) fn menu_operation(
    target: WindowTarget,
    path: &[(usize, String)],
) -> String {
    let path: Vec<String> = path
        .iter()
        .map(|(index, title)| format!("{index}={title}"))
        .collect();
    format!("menu:{}:{}", target.window_id, path.join("/"))
}

/// Choose an item of an Electron app's menu bar with a real click, once the
/// user allows it (ADR 0013, "Menu items of Electron apps"). Nothing goes
/// through accessibility while the request is outstanding: the item would
/// run twice, once as a shortcut.
pub(in crate::control::agent) async fn queued_menu_press(
    core: &Entity<Core>,
    connection: u64,
    id: DisplayId,
    p: &Args<'_>,
    target: WindowTarget,
    path: Vec<(usize, String)>,
    cx: &mut AsyncApp,
) -> Reply {
    let purpose = crate::control::turn::purpose_arg(p.0)?;
    let expect_secs = crate::control::turn::expect_seconds_arg(p.0)?;
    let area = cg::display_bounds(id);
    let app = off(cx, move || app::name(target.pid))
        .await
        .unwrap_or_else(|| "the app".into());
    let item = agent_screen_model::input_queue::MenuItem {
        target,
        area,
        app: app.clone(),
        path,
    };
    let label = agent_screen_model::menu_press::label(&item.titles());
    let reason = format!("Choose {label} in {app} with a click on its menu");
    let operation = menu_operation(target, &item.path);
    let owner = core
        .read_with(cx, |c, _| c.input_queue.owner(id, connection))
        .map_err(ControlError::invalid)?;
    let request = core
        .update(cx, |c, cx| {
            let req = c.input_queue.submit(
                owner.clone(),
                operation,
                reason,
                Some(agent_screen_model::input_queue::Plan::MenuItem(item)),
            )?;
            let (eff_purpose, eff_expect) =
                resolve_queue_intent(c, id, purpose.as_deref(), expect_secs);
            if eff_purpose.is_some() || eff_expect.is_some() {
                c.input_queue
                    .set_intent(&owner, req, eff_purpose.as_deref(), eff_expect);
            }
            cx.notify();
            Ok::<_, String>(req)
        })
        .map_err(ControlError::invalid)?;
    let params = json!({ "displayId": id, "action": "wait", "requestId": request, "timeout": 60 });
    let state = input_queue_action_as(
        core,
        connection,
        &Args(params.as_object().expect("queue params")),
        true,
        cx,
    )
    .await?;
    let r = &state["requests"][0];
    let ran = match r["state"].as_str() {
        Some("completed") => true,
        Some("stopped") if r["stopReason"] != "Replaced" && r["stopReason"] != "Withdrawn" => false,
        state_now => {
            let next = if state_now == Some("declined") {
                "The user declined: pressing the same item again returns this answer. Press it with real_input: false to send it as the shortcut, or call request_help."
            } else {
                "The click runs with the user's pointer once they allow it and while your call waits: press the same item again to wait again, or use input_queue to inspect or withdraw it. To send it as the shortcut instead, withdraw the request and press the item with real_input: false."
            };
            return Err(ControlError::input_pending(
                format!(
                    "{label} needs a real click, as Electron takes an item pressed through accessibility for its shortcut. No click was sent, and the item was not pressed through accessibility either. Input queue status: {state}. {}{next}",
                    mode_note(&state),
                ),
                state.get("queue").and_then(Value::as_array).cloned(),
            ));
        }
    };
    // The session is done with the user's pointer unless it has more
    // waiting: the approval ends and their pointer and app come back.
    core.update(cx, |c, cx| {
        c.input_queue.loan_done(&owner, request);
        cx.notify();
    });
    if ran {
        return reply(json!({
            "route": "real_input",
            "requestId": request,
            "note": format!("Chose {label} with a real click on the display's menu bar, as the user allowed. Electron saw a click, not a shortcut."),
        }));
    }
    Err(ControlError::failed(format!(
        "Choosing {label} with the user's pointer stopped ({}{}). No key was sent and any menu it opened was closed. Take a screenshot before retrying. Input queue status: {state}",
        r["stopReason"].as_str().unwrap_or("stopped"),
        r["failure"]
            .as_str()
            .map(|f| format!(": {f}"))
            .unwrap_or_default(),
    )))
}
