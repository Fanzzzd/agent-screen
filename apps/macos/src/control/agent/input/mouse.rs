//! Click, drag, and mouse-button actions.

use super::super::displays::lifetime::{ended_during_lifetime_in, input_display};
use super::super::elements::own_windows;
use super::super::queue::gestures::{queued_click, queued_drag, real_click_button};
use super::super::user_display::{
    display_binding, hit_user_display_at, live_user_display_guard, queued_direct_input,
};
use super::super::{Args, reply};
use super::drag_route::{modifier_bits, pipe_drag, unmapped, web_route};
use super::keyboard::{app_busy, forwarder_stopped};
use super::popups::{aimed_at, aimed_popup, forget_shown, pointer_point, popup_closed};
use super::{
    Arm, GRAB, HOLDS, Hold, drag_to, ensure_still_acting, foreign_point_error, global,
    guard_agent_point, guard_prompt_point, live_generation, modifiers, outside_menu_bar,
    show_pointer, stopped_input, target, title_bar_for,
};
use crate::control::server::ControlError;
use crate::control::shared_app::Beside;
use crate::control::{off, shared_app};
use crate::core::Core;
use crate::mac::devtools::Route;
use crate::mac::input::{Button, Sent};
use crate::mac::{ax, cg, devtools, windows};
use agent_screen_model::real_click;
use agent_screen_model::shared_app::{ClickEnd, Front, bound_click_reaches};
use gpui::{AsyncApp, Entity};
use serde_json::json;

pub(in crate::control::agent) async fn click_action(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Arm, ControlError> {
    let (id, point) = target(core, p, cx).await?;
    let initial = core.read_with(cx, |c, _| c.displays.get(id).map(|d| (d.kind, d.lifetime)));
    let ensure_same_live = |cx: &AsyncApp| -> Result<(), ControlError> {
        core.read_with(cx, |c, _| {
            if initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
                Ok(())
            } else {
                Err(ended_during_lifetime_in(c, id, initial))
            }
        })
    };
    let button =
        Button::parse(p.string("button").as_deref().unwrap_or("left")).ok_or_else(|| {
            ControlError::invalid(format!(
                "unknown button {}",
                p.string("button").unwrap_or_default()
            ))
        })?;
    let modifiers = modifiers(p)?;
    let count = p.int("count").unwrap_or(1);
    let binding = display_binding(core, id, cx);
    if binding.kind == crate::model::DisplayKind::User {
        live_user_display_guard(core, &binding, cx)?;
        let click = real_click::Click::new(real_click_button(button), count).ok_or_else(|| {
            ControlError::invalid(
                "a click on a physical display presses its button one to three times",
            )
        })?;
        let target_pid = hit_user_display_at(point, cx).await?;
        let area = cg::display_bounds(id);
        let (x, y) = real_click::display_point(point, area);
        let verb = match click.verb() {
            real_click::Verb::Click => "Click",
            real_click::Verb::DoubleClick => "Double-click",
            real_click::Verb::TripleClick => "Triple-click",
            real_click::Verb::RightClick => "Right-click",
            real_click::Verb::MiddleClick => "Middle-click",
        };
        return Ok(Arm::Early(
            queued_direct_input(
                core,
                connection,
                &binding,
                p,
                format!(
                    "direct-click:{id}:{x}:{y}:{:?}:{count}:{}",
                    click.button,
                    modifier_bits(modifiers)
                ),
                format!("{verb} at ({x}, {y}) on the user's screen"),
                target_pid,
                agent_screen_model::input_queue::DirectAction::Click {
                    at: point,
                    click,
                    flags: crate::mac::input::flags(modifiers).0,
                },
                cx,
            )
            .await,
        ));
    }
    outside_menu_bar(id, point)?;
    let captured_forwarder = core.update(cx, |c, _| c.forwarder(id));
    // The pop-up the agent's screenshot showed at the point, if the click
    // is aimed at one: no press goes anywhere else (#348).
    let aim = aimed_popup(p);
    // The agent saw a background click have no effect and asks for
    // the user's pointer (ADR 0013, "Clicks"). Nothing goes out on
    // the background route meanwhile.
    if p.flag("realInput") {
        guard_agent_point(core, id, point, cx).await?;
        // The menu a real right click opens would close when the
        // user's front app comes back.
        // So would a Control-held left click's.
        let pressed = real_click_button(button);
        if real_click::opens_menu(pressed, modifiers.control) {
            return Err(ControlError::invalid(real_click::NO_MENU_CLICK));
        }
        let click = real_click::Click::new(pressed, count).ok_or_else(|| {
            ControlError::invalid(
                "a click with the user's pointer presses its button one to three times",
            )
        })?;
        return Ok(Arm::Early(
            queued_click(
                core, connection, id, initial, point, click, modifiers, aim, p, cx,
            )
            .await,
        ));
    }
    // Check foreign-display ownership and find the top window in one
    // window-list pass. A window of the user's front app, beside the
    // window they work in: a posted click would make it key and take
    // their typing (#110).
    guard_prompt_point(id, point, cx).await?;
    let checked = off(cx, move || crate::mac::input::click_check_at(id, point)).await;
    let hit_window = match checked {
        Err((target, owner_display)) => {
            return Err(foreign_point_error(core, id, target, owner_display, cx));
        }
        Ok(window) => window,
    };
    // The accessibility routes below press the window found here by
    // itself: for a click aimed at a pop-up, only while the pop-up is what
    // a press at the point hits. The posted press checks again as it goes
    // out.
    aimed_at(id, p, aim, point, cx).await?;
    // A queued element action's click: only to the element's own window,
    // found by the window that hosts what is at the point, as the queue
    // kept it and as the press checks it going out.
    let own = own_windows(p);
    let mut bound_to = None;
    if let Some(own) = &own {
        let host = off(cx, move || {
            crate::mac::input::host_at(point).map(|(w, _)| w)
        })
        .await;
        if !bound_click_reaches(host.map(|h| h.window_id), own) {
            return Err(ControlError::failed(
                "the element's window is no longer at its center, as when it moved or another window covers it, so the queued click was not sent. Take a screenshot and get_window_state before you act again",
            ));
        }
        bound_to = host;
    }
    // A bound click is checked against the user's focus by its host
    // window, so a hosted panel waits beside the user's window too.
    let front_target = match own {
        Some(_) => bound_to,
        None => hit_window.map(|(t, _)| t),
    };
    if let Some(target) = front_target {
        let plain = modifiers == Default::default();
        let left = button == Button::Left;
        let (front, focused) = shared_app::front(target, cx).await;
        // With focus unknown, only an app with a window on the
        // user's screens may have theirs focused.
        let shared = front
            .shared(front == Front::FocusUnknown && shared_app::user_window(target.pid, cx).await);
        match (front, focused) {
            (Front::OtherFocused, Some(focused)) => {
                ensure_same_live(cx)?;
                if captured_forwarder.agent_stopped() {
                    return Err(stopped_input(id, "the click", false));
                }
                // Keys go to this window from now on, as after a
                // click. The app is in front, so this sends no
                // focus record.
                let _ = show_pointer(core, id, point, true, cx);
                captured_forwarder.focus(target).await;
                ensure_same_live(cx)?;
                if captured_forwarder.agent_stopped() {
                    return Err(stopped_input(id, "the click", false));
                }
                let beside = Beside { target, focused };
                return Ok(Arm::Early(
                    shared_app::click(
                        core,
                        id,
                        initial,
                        point,
                        beside,
                        left,
                        count,
                        !plain,
                        &captured_forwarder,
                        cx,
                    )
                    .await
                    .and_then(reply),
                ));
            }
            // The user's window may have focus: no focus record,
            // and nothing posted (#110).
            _ if shared => {
                ensure_same_live(cx)?;
                if captured_forwarder.agent_stopped() {
                    return Err(stopped_input(id, "the click", false));
                }
                let _ = show_pointer(core, id, point, true, cx);
                return Ok(Arm::Early(
                    shared_app::click_unverified(
                        core,
                        id,
                        initial,
                        point,
                        target,
                        left,
                        count,
                        !plain,
                        &captured_forwarder,
                        cx,
                    )
                    .await
                    .and_then(reply),
                ));
            }
            _ => {}
        }
    }
    ensure_same_live(cx)?;
    if captured_forwarder.agent_stopped() {
        return Err(stopped_input(id, "the click", false));
    }
    let _ = show_pointer(core, id, point, true, cx);
    let forwarder = captured_forwarder;
    // A queued element click checks the user's focus again as it goes out.
    let check_front = own.is_some();
    // An app that shows its pop-ups only while in front closes the one
    // this click opens at once: watch for it, so the reply can say so
    // (ADR 0028).
    let watching = match hit_window {
        Some((window, _)) => {
            let before = off(cx, crate::mac::popups::before).await;
            Some(crate::mac::popups::watch(id, window.pid, before))
        }
        None => None,
    };
    let clicked = forwarder
        .click_in(
            point,
            button,
            count,
            modifiers,
            own,
            check_front,
            aim.map(|aim| aim.window),
        )
        .await;
    let (hit, stopped) = (clicked.hit, clicked.stopped);
    if let Some(watching) = watching {
        if hit.is_some() && !stopped && clicked.end() == ClickEnd::Sent {
            watching.sent();
        } else {
            watching.forget();
        }
    }
    if hit.is_none()
        && !stopped
        && let Some(busy) = app_busy(core, &forwarder, cx).await
    {
        return Err(busy);
    }
    // The pop-up closed between the first look and the press, as when the
    // grant that held its app in front ended: nothing went to the window
    // under it. After a first press landed on it, a double click's second
    // has nowhere to go, as on a Close button.
    if clicked.closed && hit.is_none() && !stopped {
        forget_shown(id);
        return Err(popup_closed(id, p));
    }
    if !stopped {
        match clicked.end() {
            // The user went back to their window of the app as the click
            // was about to go out: nothing was sent, and it waits again
            // (`front_queue`).
            ClickEnd::Wait => {
                if let Some(host) = clicked.front_took {
                    return Err(shared_app::took_focus(host));
                }
            }
            // Cut after its first press: final, never queued again.
            ClickEnd::Partial => {
                if let Some(window) = hit {
                    shared_app::note_click(id, window, point);
                }
                return Err(shared_app::partial_click(count));
            }
            // A queued element click whose window left the point while it
            // went out: nothing was sent.
            ClickEnd::Nothing if bound_to.is_some() => {
                return Err(ControlError::failed(
                    "the element's window is no longer at its center, as when it moved or another window covers it, so the queued click was not sent. Take a screenshot and get_window_state before you act again",
                ));
            }
            ClickEnd::Sent | ClickEnd::Nothing => {}
        }
    }
    if let Some(window) = hit {
        shared_app::note_click(id, window, point);
    }
    if stopped {
        return Err(stopped_input(id, "the click", hit.is_some()));
    }
    Ok(Arm::Finish(match hit {
        Some(window) => Ok(json!({ "windowId": window.window_id })),
        None => Err(ControlError::not_found(format!(
            "nothing at ({}, {}): no window there to click",
            p.number("x").unwrap_or(0.0) as i64,
            p.number("y").unwrap_or(0.0) as i64
        ))),
    }))
}

pub(in crate::control::agent) async fn drag_action(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Arm, ControlError> {
    let id = input_display(core, p, cx).await?;
    let from = global(core, id, p.require("fromX")?, p.require("fromY")?, cx)?;
    let to = global(core, id, p.require("toX")?, p.require("toY")?, cx)?;
    let modifiers = modifiers(p)?;
    let binding = display_binding(core, id, cx);
    if binding.kind == crate::model::DisplayKind::User {
        live_user_display_guard(core, &binding, cx)?;
        let button =
            Button::parse(p.string("button").as_deref().unwrap_or("left")).unwrap_or(Button::Left);
        let target_pid = hit_user_display_at(from, cx).await?;
        // Also reject dragging onto Agent Screen's own UI at enqueue time.
        let _ = hit_user_display_at(to, cx).await?;
        let area = cg::display_bounds(id);
        let (fx, fy) = real_click::display_point(from, area);
        let (tx, ty) = real_click::display_point(to, area);
        let button_tag = match button {
            Button::Left => "left",
            Button::Right => "right",
            Button::Middle => "middle",
        };
        return Ok(Arm::Early(
            queued_direct_input(
                core,
                connection,
                &binding,
                p,
                format!(
                    "direct-drag:{id}:{fx}:{fy}:{tx}:{ty}:{button_tag}:{}",
                    modifier_bits(modifiers)
                ),
                format!("Drag from ({fx}, {fy}) to ({tx}, {ty}) on the user's screen"),
                target_pid,
                agent_screen_model::input_queue::DirectAction::Drag {
                    from,
                    to,
                    button: real_click_button(button),
                    flags: crate::mac::input::flags(modifiers).0,
                },
                cx,
            )
            .await,
        ));
    }
    outside_menu_bar(id, from)?;
    guard_agent_point(core, id, from, cx).await?;
    guard_agent_point(core, id, to, cx).await?;
    // The pop-up the agent's screenshot showed at the drag's start, if it
    // is aimed at one: no route presses anything else (#348).
    let aim = aimed_popup(p);
    let aimed = (aim, p);
    if p.flag("realInput") {
        return Ok(Arm::Early(
            queued_drag(
                core,
                connection,
                id,
                (from, Some(to)),
                modifiers,
                "Requested real-input retry",
                aimed,
                cx,
            )
            .await,
        ));
    }
    // A drag on a title bar moves the window, which posted events
    // can't do.
    if let Some(grab) = title_bar_for(id, from, aim, cx).await {
        aimed_at(id, p, aim, from, cx).await?;
        show_pointer(core, id, to, false, cx);
        if !drag_to(grab, to, cx).await {
            return Err(ControlError::failed(
                "the app would not let its window move",
            ));
        }
        return Ok(Arm::Early(reply(
            json!({ "movedWindow": true, "route": "placement" }),
        )));
    }
    // A drag from one window to another needs a system drag
    // session, which follows only the real pointer: posted, it
    // only selects what it grabbed (#166, ADR 0013, "Drags
    // between windows").
    let ends = off(cx, move || {
        let at = |p| crate::mac::input::window_at(p).map(|(w, _)| w);
        (at(from), at(to))
    })
    .await;
    if agent_screen_model::real_drag::between_windows(ends.0, ends.1) {
        return Ok(Arm::Early(
            queued_drag(
                core,
                connection,
                id,
                (from, Some(to)),
                modifiers,
                agent_screen_model::real_drag::BETWEEN_WINDOWS,
                aimed,
                cx,
            )
            .await,
        ));
    }
    // A web page takes a drag through the app's DevTools pipe, or
    // not at all (#37, ADR 0010).
    let refused = match web_route(from, cx).await {
        Route::Pipe(page) => {
            aimed_at(id, p, aim, from, cx).await?;
            return Ok(Arm::Early(
                pipe_drag(core, id, page, from, to, modifiers, cx).await,
            ));
        }
        Route::Refused(app) => Some(app),
        Route::Unmapped(why) => return Err(unmapped(why)),
        Route::Posted => None,
    };
    if let Some((target, _)) = off(cx, move || crate::mac::input::window_at(from)).await {
        // A slider's drag sets its value through accessibility.
        aimed_at(id, p, aim, from, cx).await?;
        let forwarder = core.update(cx, |c, _| c.forwarder(id));
        let guard = forwarder.clone();
        let changed = off(cx, move || {
            ax::drag_slider(target, from, to, || {
                !guard.agent_stopped() && windows::on_display(id).iter().any(|w| w.target == target)
            })
        })
        .await;
        if forwarder.agent_stopped() {
            return Err(ControlError::takeover(
                "input stopped during slider routing; inspect its current value before retrying",
            ));
        }
        let changed = changed.map_err(ControlError::failed)?;
        if changed {
            show_pointer(core, id, to, false, cx);
            return Ok(Arm::Early(reply(json!({ "route": "accessibility" }))));
        }
    }
    if let Some(app) = refused {
        return Ok(Arm::Early(
            queued_drag(
                core,
                connection,
                id,
                (from, Some(to)),
                modifiers,
                &devtools::refused_message(&app),
                aimed,
                cx,
            )
            .await,
        ));
    }
    shared_app::posted_press_allowed(from, "drag", cx).await?;
    let forwarder = show_pointer(core, id, from, true, cx);
    let Ok(dragged) = forwarder
        .drag(from, to, modifiers, aim.map(|aim| aim.window))
        .await
    else {
        forget_shown(id);
        return Err(popup_closed(id, p));
    };
    if dragged == Sent::Nowhere && forwarder.agent_stopped() {
        return Err(stopped_input(id, "the drag", false));
    }
    let released = match dragged {
        Sent::Stopped(at) => at,
        _ => to,
    };
    show_pointer(core, id, released, false, cx);
    if matches!(dragged, Sent::Stopped(_)) {
        return Err(ControlError::takeover(format!(
            "the user took over display {id} during the drag, which let go short of its target; near the start, the release may have acted on what it grabbed. Call wait_for_control to wait until they hand it back."
        )));
    }
    if dragged == Sent::Nowhere
        && let Some(busy) = app_busy(core, &forwarder, cx).await
    {
        return Err(busy);
    }
    if dragged == Sent::Nowhere {
        return Err(ControlError::not_found(format!(
            "nothing at ({}, {}) to drag",
            p.number("fromX").unwrap_or(0.0) as i64,
            p.number("fromY").unwrap_or(0.0) as i64
        )));
    }
    Ok(Arm::Finish(Ok(json!({ "route": "posted" }))))
}

pub(in crate::control::agent) async fn mouse_button_action(
    core: &Entity<Core>,
    connection: u64,
    down: bool,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Arm, ControlError> {
    let id = input_display(core, p, cx).await?;
    let generation = live_generation(core, id, cx);
    // The pop-up the agent's screenshot showed where the press goes, if it
    // is aimed at one: no route presses anything else (#348).
    let aim = aimed_popup(p).filter(|_| down);
    let aimed = (aim, p);
    // Without a point the button acts where the Agent Pointer is. A press
    // aimed at a pop-up goes where `handle` looked for it.
    let point = match (aim, p.number("x"), p.number("y")) {
        (Some(aim), ..) => aim.at,
        (None, Some(x), Some(y)) => global(core, id, x, y, cx)?,
        _ => pointer_point(core, id, cx)
            .ok_or_else(|| ControlError::invalid("no pointer position yet; give a coordinate"))?,
    };
    if down {
        outside_menu_bar(id, point)?;
        guard_agent_point(core, id, point, cx).await?;
        ensure_still_acting(core, id, generation, "before the press started", cx)?;
    }
    let grabbed = GRAB.with(|g| g.borrow_mut().remove(&id));
    if down && let Some(grab) = title_bar_for(id, point, aim, cx).await {
        aimed_at(id, p, aim, point, cx).await?;
        ensure_still_acting(core, id, generation, "while the press started", cx)?;
        show_pointer(core, id, point, true, cx);
        let window = grab.target.window_id;
        GRAB.with(|g| g.borrow_mut().insert(id, grab));
        return Ok(Arm::Early(reply(json!({ "windowId": window }))));
    }
    if !down && let Some(grab) = grabbed {
        show_pointer(core, id, point, false, cx);
        drag_to(grab, point, cx).await;
        return Ok(Arm::Early(reply(
            json!({ "windowId": grab.target.window_id }),
        )));
    }
    let modifiers = modifiers(p)?;
    if down {
        ensure_still_acting(core, id, generation, "before the press started", cx)?;
    }
    // A press in a web page goes through the app's DevTools pipe,
    // and so do the moves and the release after it (#37, ADR 0010).
    let held = HOLDS.with(|h| h.borrow_mut().remove(&id));
    if let Some(Hold::Pipe(drag)) = held {
        if down {
            off(cx, move || drag.cancel()).await;
        } else {
            show_pointer(core, id, point, false, cx);
            let window = drag.window();
            off(cx, move || drag.release(point)).await.map_err(|e| {
                ControlError::failed(format!("the release didn't reach the page: {e}"))
            })?;
            return Ok(Arm::Early(reply(json!({ "windowId": window }))));
        }
    }
    if down && p.flag("realInput") {
        return Ok(Arm::Early(
            queued_drag(
                core,
                connection,
                id,
                (point, None),
                modifiers,
                "Requested real-input press",
                aimed,
                cx,
            )
            .await,
        ));
    }
    if down {
        let route = web_route(point, cx).await;
        ensure_still_acting(core, id, generation, "before the press was sent", cx)?;
        match route {
            Route::Pipe(page) => {
                aimed_at(id, p, aim, point, cx).await?;
                // Keys go to the window pressed, as after a click.
                let window = page.window();
                show_pointer(core, id, point, true, cx).focus(window).await;
                ensure_still_acting(core, id, generation, "before the press was sent", cx)?;
                let window = window.window_id;
                let bits = modifier_bits(modifiers);
                let drag = off(cx, move || devtools::Drag::press(page, point, bits))
                    .await
                    .map_err(|e| {
                        ControlError::failed(format!("the press didn't reach the page: {e}"))
                    })?;
                if let Err(err) = ensure_still_acting(
                    core,
                    id,
                    generation,
                    "while the press started; the button was let go",
                    cx,
                ) {
                    off(cx, move || drag.cancel()).await;
                    return Err(err);
                }
                HOLDS.with(|h| h.borrow_mut().insert(id, Hold::Pipe(drag)));
                return Ok(Arm::Early(reply(json!({ "windowId": window }))));
            }
            Route::Unmapped(why) => return Err(unmapped(why)),
            Route::Refused(app) => {
                return Ok(Arm::Early(
                    queued_drag(
                        core,
                        connection,
                        id,
                        (point, None),
                        modifiers,
                        &devtools::refused_message(&app),
                        aimed,
                        cx,
                    )
                    .await,
                ));
            }
            Route::Posted => {}
        }
        shared_app::posted_press_allowed(point, "press", cx).await?;
        ensure_still_acting(core, id, generation, "before the press was sent", cx)?;
    }
    let forwarder = show_pointer(core, id, point, down, cx);
    let Ok(hit) = forwarder
        .button(point, down, modifiers, aim.map(|aim| aim.window))
        .await
    else {
        forget_shown(id);
        return Err(popup_closed(id, p));
    };
    if hit.is_none()
        && let Some(busy) = app_busy(core, &forwarder, cx).await
    {
        return Err(busy);
    }
    Ok(Arm::Finish(match hit {
        Some(window) => Ok(json!({ "windowId": window.window_id })),
        None if down && forwarder_stopped(core, id, cx) => Err(ControlError::takeover(format!(
            "the user took over display {id}, so the press was not sent. Call wait_for_control to wait until they hand it back."
        ))),
        None if down => Err(ControlError::not_found(
            "nothing under the pointer to press on",
        )),
        None => Err(ControlError::invalid("the left button is not down")),
    }))
}
