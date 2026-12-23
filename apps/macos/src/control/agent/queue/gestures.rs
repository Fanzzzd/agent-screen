//! Queues gestures that need the user’s pointer.

use super::super::displays::lifetime::ended_during_lifetime_in;
use super::super::elements::stale::{stale, stale_loan};
use super::super::input::drag_route::modifier_bits;
use super::super::input::popups::{Aimed, aimed_at, forget_shown, popup_closed};
use super::super::input::show_pointer;
use super::super::{Args, reply};
use super::{
    ended_unrun, interrupted_note, mode_note, sent_note, stopped_midway, submit_with_intent,
    wait_submitted_request,
};

pub(in crate::control::agent) fn click_verb_label(verb: real_click::Verb) -> &'static str {
    match verb {
        real_click::Verb::Click => "Click",
        real_click::Verb::DoubleClick => "Double-click",
        real_click::Verb::TripleClick => "Triple-click",
        real_click::Verb::RightClick => "Right-click",
        real_click::Verb::MiddleClick => "Middle-click",
    }
}
use crate::control::off;
use crate::control::server::{ControlError, Reply};
use crate::core::Core;
use crate::mac::input::Button;
use crate::mac::{app, ax, cg, windows};
use crate::model::{DEFAULT_SIZE, DisplayId, Rect, WindowTarget, shot_scale};
use agent_screen_model::input_queue::{Owner, Plan, RequestId};
use agent_screen_model::menu_press::MenuPath;
use agent_screen_model::open_menu::{AIM_GONE, AIM_GONE_AFTER_PRESS};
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
    let (purpose, expect_secs) = super::super::wire::turn_intent_arg(p)?;
    let owner = core
        .read_with(cx, |c, _| c.input_queue.owner(id, connection))
        .map_err(ControlError::invalid)?;
    let request = core
        .update(cx, |c, cx| {
            submit_with_intent(
                c,
                id,
                &owner,
                operation,
                reason,
                plan.map(Plan::Drag),
                purpose.as_deref(),
                expect_secs,
                cx,
            )
        })
        .map_err(ControlError::invalid)?;
    let state = wait_submitted_request(core, connection, id, &owner, request, cx)
        .await?
        .state;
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
        Some("stopped") if r["failure"].as_str() == Some(AIM_GONE) => {
            forget_shown(id);
            Err(popup_closed(id, p))
        }
        _ if stopped_midway(r) => {
            if r["failure"].as_str() == Some(AIM_GONE_AFTER_PRESS) {
                forget_shown(id);
            }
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
        _ if r["state"] == "stopped" => {
            Err(ended_unrun(r, "The drag", "No drag or press was sent."))
        }
        _ => Err(ControlError::input_pending(
            format!(
                "{why} {} Input queue status: {state}. {}{}",
                sent_note(r, "No drag or press was sent."),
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
/// outstanding, so the click never runs twice. A click on a `named`
/// element waits as that element's, and goes out only while it still is
/// what the agent saw.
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
    element: Option<(ax::Named, Vec<u32>)>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Reply {
    if !click.supported_on_agent_display(modifiers.control) {
        return Err(ControlError::invalid(real_click::UNSUPPORTED_CLICK));
    }
    super::super::input::guard_agent_point(core, id, at, cx).await?;
    let (aim, named, own) = match element {
        Some((named, own)) => {
            let area = cg::display_bounds(id);
            let scale = super::super::screenshot::display_scale(core, id, cx);
            let pixel = ((at.0 - area.x) * scale, (at.1 - area.y) * scale);
            let aim =
                super::super::input::popups::popup_at(core, id, at, Some(pixel), p, cx).await?;
            (aim, Some(named), Some(own))
        }
        None => (
            super::super::input::popups::aimed_popup(p),
            None,
            super::super::wire::own_windows(p),
        ),
    };
    // A click aimed at a pop-up asks for the user's pointer only while the
    // pop-up is at its point, and the loan clicks only then (#348).
    aimed_at(id, p, aim, at, cx).await?;
    let plan = click_plan(id, at, click, modifiers, aim, cx).await?;
    // A window may have covered the element since its center was read.
    // Bind the actual hit, including a menu, before the loan takes over.
    if let Some(own) = own
        && !own.contains(&plan.menu.map_or(plan.target, |(menu, _)| menu).window_id)
    {
        return Err(ControlError::failed(
            "the element's window is no longer at its center. Nothing was sent. Call get_window_state again",
        ));
    }
    let (x, y) = real_click::display_point(at, plan.area);
    let verb = click_verb_label(click.verb());
    let reason = format!(
        "{verb} at ({x}, {y}) in {} with the user's pointer",
        plan.app
    );
    let operation = match &named {
        Some(named) => {
            let element = u64::try_from(named.number()).unwrap_or(u64::MAX);
            real_click::element_operation(id, named.window().window_id, element, click)
        }
        None => real_click::operation(plan.target.window_id, at, click, modifier_bits(modifiers)),
    };
    let (purpose, expect_secs) = super::super::wire::turn_intent_arg(p)?;
    let (owner, request) = core.update(cx, |c, cx| {
        if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
            return Err(ended_during_lifetime_in(c, id, initial));
        }
        let owner = c
            .input_queue
            .owner(id, connection)
            .map_err(ControlError::invalid)?;
        if let Some(named) = &named {
            let still = named.stamp().still();
            still.map_err(|why| stale(named.number(), why))?;
        }
        let token = named.map(crate::loan::stash_direct_element);
        let plan = agent_screen_model::input_queue::Click {
            asked_ms: c.input_queue.now(),
            named: token,
            ..plan
        };
        let request = submit_with_intent(
            c,
            id,
            &owner,
            operation,
            reason,
            Some(Plan::Click(plan)),
            purpose.as_deref(),
            expect_secs,
            cx,
        )
        .inspect_err(|_| {
            if let Some(token) = token {
                crate::loan::release_direct_element(token);
            }
        })
        .map_err(ControlError::invalid)?;
        for retired in c.input_queue.drain_retired_element_tokens() {
            crate::loan::release_direct_element(retired);
        }
        Ok((owner, request))
    })?;
    submitted_click(core, connection, id, (&owner, request), aim, p, cx).await
}

/// Waits for click `request` and says what came of it: of a new one, or of
/// one the same call asked for before.
pub(in crate::control::agent) async fn submitted_click(
    core: &Entity<Core>,
    connection: u64,
    id: DisplayId,
    (owner, request): (&Owner, RequestId),
    aim: Option<Aimed>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Reply {
    let (asked, operation) = core
        .read_with(cx, |c, _| {
            let Some(Plan::Click(click)) = c.input_queue.plan(request) else {
                return None;
            };
            let operation = c.input_queue.queue.request(request)?.operation.clone();
            Some((click.clone(), operation))
        })
        .ok_or_else(|| {
            ControlError::failed("this click's request is over and cleared; take a screenshot to see whether it ran before you ask again")
        })?;
    let (at, click, target) = (asked.at, asked.click, asked.target);
    let (x, y) = real_click::display_point(at, asked.area);
    let verb = click_verb_label(click.verb());
    let super::Submission { state, popup } =
        wait_submitted_request(core, connection, id, owner, request, cx).await?;
    let r = &state["requests"][0];
    let ran = click_ran(r, &state, verb, (x, y))?;
    let changed = r["failure"].as_str() == Some(real_click::CONTENT_CHANGED);
    let (waited, refusals) = core.update(cx, |c, cx| {
        let waited = real_click::waited_seconds(asked.asked_ms, c.input_queue.now());
        let refusals = c
            .input_queue
            .content_changed(owner, changed.then_some(operation.as_str()));
        cx.notify();
        (waited, refusals)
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
            describe_popup(core, id, popup, held, click.button, &mut out, cx);
        }
        return reply(out);
    }
    if changed && refusals >= 2 {
        return Err(ControlError::failed(format!(
            "Nothing was clicked: what is under ({x}, {y}) changed again while the request waited, {waited} s this time, so that area keeps changing, as a video or an animation does. Asking again would likely end the same way, and asks the user again. Use act_on_element on the element there instead, or call request_help."
        )));
    }
    match r["failure"].as_str() {
        Some(AIM_GONE) => {
            if let Some(aim) = aim {
                aim.forget_if_shown(id);
            }
            return Err(popup_closed(id, p));
        }
        Some(AIM_GONE_AFTER_PRESS) => forget_shown(id),
        Some(why @ crate::loan::STALE_ELEMENT) => return Err(stale_loan(why)),
        _ => {}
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

fn click_ran(
    r: &Value,
    state: &Value,
    verb: &str,
    (x, y): (impl std::fmt::Display, impl std::fmt::Display),
) -> Result<bool, ControlError> {
    Ok(match r["state"].as_str() {
        Some("completed") => true,
        _ if stopped_midway(r) => false,
        Some("stopped") => {
            return Err(ended_unrun(
                r,
                &format!("The {} at ({x}, {y})", verb.to_lowercase()),
                "No click was sent.",
            ));
        }
        state_now => {
            let next = if state_now == Some("declined") {
                "The user declined: the same click again returns this answer. Use another way, such as act_on_element, or call request_help."
            } else {
                "The click runs with the user's pointer once they allow it and while your call waits: make the same click with real_input again to wait again, or use input_queue to inspect or withdraw it."
            };
            return Err(ControlError::input_pending(
                format!(
                    "The {} at ({x}, {y}) waits for the user to allow their pointer. {} Input queue status: {state}. {}{next}",
                    verb.to_lowercase(),
                    sent_note(r, "No click was sent, not on the background route either."),
                    mode_note(state),
                ),
                state.get("queue").and_then(Value::as_array).cloned(),
            ));
        }
    })
}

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
            ax::ensure_web_tree(target);
        }
        let (element, framed) = ax::target_at(ax_pid, at, std::time::Duration::from_secs(1), true);
        let region = real_click::look_region(at, area, hit_frame, framed);
        (region, crate::mac::screenshot::samples(id, region), element)
    })
    .await;
    tracing::info!(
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
        named: None,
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
    button: real_click::Button,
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
    if held && button == real_click::Button::Right {
        out["note"] = json!(format!(
            "{named} The app stays in front for up to {} s. Check the menu in the display screenshot and choose the visible item now with computer left_click and real_input: true.",
            agent_screen_model::popup_hold::POPUP_HOLD_CAP_MS / 1000
        ));
        return;
    }
    out["note"] = json!(if held {
        held_popup_note(&named)
    } else {
        // A grant the user opened, or one their touch ended: the
        // front app is back, which closes such a pop-up.
        format!(
            "{named} The approval ended with the click and the user's front app came back, and an app that shows its pop-ups only while in front closes them then: check the screenshot before you click in it. Agent Screen keeps such a pop-up open for your next action only in the Auto and YOLO Autonomy Modes."
        )
    });
}

fn held_popup_note(named: &str) -> String {
    let idle = agent_screen_model::popup_hold::POPUP_HOLD_CAP_MS / 1000;
    let max = agent_screen_model::popup_hold::POPUP_HOLD_MAX_MS / 1000;
    format!(
        "{named} Agent Screen keeps the app in front of the user's app until your next click, scroll, drag or element action on this display runs, the pop-up closes, the user touches the mouse or keyboard, or the {idle} s timer expires. Choose an item with a normal click. If the click focused a field, use key or type to enter text first. Both restart the {idle} s timer. This hold ends no later than {max} s after the click that opened the pop-up. Return, Escape and Tab end the hold unless a pop-up stays open. Use real_input again only for a click that opens another pop-up. That click starts a new hold."
    )
}

/// The Input Queue's token for a real click on a menu item: the same press
/// made again finds its request, even after the app rebuilt its menus.
pub(in crate::control::agent) fn menu_operation(target: WindowTarget, path: &MenuPath) -> String {
    format!("menu:{}:{}", target.window_id, path.token())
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
    path: MenuPath,
    cx: &mut AsyncApp,
) -> Reply {
    let (purpose, expect_secs) = super::super::wire::turn_intent_arg(p)?;
    let area = cg::display_bounds(id);
    let app = off(cx, move || app::name(target.pid))
        .await
        .unwrap_or_else(|| "the app".into());
    let label = path.label();
    let reason = format!("Choose {label} in {app} with a click on its menu");
    let operation = menu_operation(target, &path);
    let item = agent_screen_model::input_queue::MenuItem {
        target,
        area,
        app,
        path,
    };
    let owner = core
        .read_with(cx, |c, _| c.input_queue.owner(id, connection))
        .map_err(ControlError::invalid)?;
    let request = core
        .update(cx, |c, cx| {
            submit_with_intent(
                c,
                id,
                &owner,
                operation,
                reason,
                Some(Plan::MenuItem(item)),
                purpose.as_deref(),
                expect_secs,
                cx,
            )
        })
        .map_err(ControlError::invalid)?;
    let state = wait_submitted_request(core, connection, id, &owner, request, cx)
        .await?
        .state;
    let r = &state["requests"][0];
    let ran = menu_press_ran(r, &state, &label)?;
    if ran {
        return reply(json!({
            "route": "real_input",
            "requestId": request,
            "note": format!("Chose {label} with a real click on the display's menu bar, as the user allowed. Electron saw a click, not a shortcut."),
        }));
    }
    Err(ControlError::failed(menu_press_stopped(r, &state, &label)))
}

/// Whether the click on a menu item ran to its end; the error while it
/// waits or when it never had its turn.
fn menu_press_ran(r: &Value, state: &Value, label: &str) -> Result<bool, ControlError> {
    Ok(match r["state"].as_str() {
        Some("completed") => true,
        _ if stopped_midway(r) => false,
        Some("stopped") => {
            return Err(ended_unrun(
                r,
                &format!("The click on {label}"),
                "No click was sent.",
            ));
        }
        state_now => {
            let next = if state_now == Some("declined") {
                "The user declined: pressing the same item again returns this answer. Press it with real_input: false to send it as the shortcut, or call request_help."
            } else {
                "The click runs with the user's pointer once they allow it and while your call waits: press the same item again to wait again, or use input_queue to inspect or withdraw it. To send it as the shortcut instead, withdraw the request and press the item with real_input: false."
            };
            return Err(ControlError::input_pending(
                format!(
                    "{label} needs a real click, as Electron takes an item pressed through accessibility for its shortcut. {} Input queue status: {state}. {}{next}",
                    sent_note(
                        r,
                        "No click was sent, and the item was not pressed through accessibility either."
                    ),
                    mode_note(state),
                ),
                state.get("queue").and_then(Value::as_array).cloned(),
            ));
        }
    })
}

fn menu_press_stopped(r: &Value, state: &Value, label: &str) -> String {
    let sent = match r["sent"].as_bool() {
        Some(false) => "Nothing was clicked and no key was sent.",
        Some(true) => {
            "It had clicked by then, so the item may have been chosen. No key was sent, and the menu it used on the display was told to close."
        }
        None => "Whether it had clicked by then is not known. No key was sent.",
    };
    format!(
        "Choosing {label} with the user's pointer stopped ({}{}). {sent} Take a screenshot before retrying. Input queue status: {state}",
        r["stopReason"].as_str().unwrap_or("stopped"),
        r["failure"]
            .as_str()
            .map(|f| format!(": {f}"))
            .unwrap_or_default(),
    )
}

#[test]
fn popup_hold_copy_names_both_deadlines_and_a_new_hold() {
    let cap_s = agent_screen_model::popup_hold::POPUP_HOLD_CAP_MS / 1_000;
    let max_s = agent_screen_model::popup_hold::POPUP_HOLD_MAX_MS / 1_000;
    let note = held_popup_note("The click opened a pop-up.");
    assert!(
        note.contains(&format!("restart the {cap_s} s timer")),
        "{note}"
    );
    assert!(
        note.contains(&format!("{max_s} s after the click")),
        "{note}"
    );
    assert!(note.contains("starts a new hold"), "{note}");
}

#[test]
fn a_withdrawn_click_that_went_out_is_never_reported_as_unsent() {
    let ended = |state: &str, why: &str, sent: Value| json!({ "state": state, "stopReason": why, "sent": sent });
    let menu = |r: &Value| menu_press_ran(r, &json!({}), "Edit > Paste");
    let click = |r: &Value| click_ran(r, &json!({}), "Click", (10, 20));
    for why in ["Withdrawn", "Replaced"] {
        let sent = ended("stopped", why, json!(true));
        assert!(matches!(menu(&sent), Ok(false)), "{why}");
        assert!(matches!(click(&sent), Ok(false)), "{why}");
        let reply = menu_press_stopped(&sent, &json!({}), "Edit > Paste");
        assert!(reply.contains("It had clicked by then"), "{reply}");
        assert!(!reply.contains("Nothing was clicked"), "{reply}");
        for (unsent, says) in [
            (json!(false), "No click was sent"),
            (Value::Null, "is not known"),
        ] {
            let r = ended("stopped", why, unsent);
            for reply in [menu(&r), click(&r)] {
                let error = reply.expect_err("never had its turn");
                assert_eq!(error.code, "failed", "{error}");
                assert!(error.to_string().contains(says), "{error}");
            }
        }
    }
    let running = ended("stopping", "Withdrawn", Value::Null);
    for reply in [menu(&running), click(&running)] {
        let error = reply.expect_err("still running");
        assert_eq!(error.code, "input_pending", "{error}");
        let error = error.to_string();
        assert!(!error.contains("No click was sent"), "{error}");
    }
    let refused = ended("stopped", "Failed", json!(false));
    assert!(matches!(menu(&refused), Ok(false)));
    let reply = menu_press_stopped(&refused, &json!({}), "Edit > Paste");
    assert!(reply.contains("Nothing was clicked"), "{reply}");
}
