//! Click, drag, and mouse-button actions.

use super::super::displays::lifetime::input_display;
use super::super::queue::gestures::{queued_drag, real_click_button};
use super::super::user_display::{
    DisplayBinding, direct_point, display_binding, queued_direct_input,
};
use super::super::{Args, reply};
use super::drag_route::{modifier_bits, pipe_drag, unmapped, web_route};
use super::keyboard::{app_busy, busy_error, forwarder_stopped};
use super::named::NamedPress;
use super::popups::{Aimed, aimed_at, aimed_popup, pointer_point, popup_closed};
use super::{
    Acted, GRAB, HOLDS, check_pointer_bounds, drag_to, ensure_still_acting, finished, global_in,
    going_out, guard_agent_point, live_generation, note_sent, outside_menu_bar, show_pointer,
    stopped_input, title_bar_for,
};
use crate::control::server::{ControlError, Reply};
use crate::control::{off, shared_app};
use crate::core::Core;
use crate::mac::devtools::Route;
use crate::mac::input::{Button, Carried, Dragged, PrepareError};
use crate::mac::{ax, cg, devtools, windows};
use crate::numbers;
use gpui::{AsyncApp, Entity};
use serde_json::json;

pub(in crate::control::agent) use super::click::click_action;

pub(in crate::control::agent) async fn drag_action(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Acted {
    let id = input_display(core, p, cx).await?;
    let super::super::wire::DragParams {
        from: (from_x, from_y),
        to: (to_x, to_y),
        button,
        modifiers,
        real_input,
    } = super::super::wire::drag_params(p)?;
    let bounds = cg::display_bounds(id);
    let from = global_in(core, id, from_x, from_y, bounds, cx)?;
    let to = global_in(core, id, to_x, to_y, bounds, cx)?;
    let mut call = DragCall {
        core,
        connection,
        id,
        p,
        from,
        to,
        button,
        modifiers,
        named: None,
    };
    let binding = display_binding(core, id, cx);
    if binding.kind == crate::model::DisplayKind::User {
        return call.on_user_display(&binding, cx).await;
    }
    let generation = live_generation(core, id, cx);
    outside_menu_bar(id, from)?;
    prepare_press(core, id, bounds, &[from, to], cx).await?;
    ensure_still_acting(core, id, generation, "before the drag started", cx)?;
    // The pop-up the agent's screenshot showed at the drag's start, if it
    // is aimed at one: no route presses anything else (#348).
    let aim = aimed_popup(p);
    call.named = NamedPress::look(id, p, from, cx).await?;
    if real_input {
        return Ok(call.queue("Requested real-input retry", aim, cx).await);
    }
    if let Some(answer) = call.routed(aim, cx).await? {
        return Ok(answer);
    }
    call.post(aim, cx).await
}

async fn prepare_press(
    core: &Entity<Core>,
    id: crate::model::DisplayId,
    bounds: crate::model::Rect,
    points: &[(f64, f64)],
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    let forwarder = core.update(cx, |c, _| c.forwarder(id));
    forwarder
        .prepare_agent_points(points, async |at| {
            check_pointer_bounds(bounds, cg::display_bounds(id), at)?;
            guard_agent_point(core, id, at, cx).await
        })
        .await
        .map_err(|error| prepare_error(core, error, cx))?;
    let now = cg::display_bounds(id);
    for &at in points {
        check_pointer_bounds(bounds, now, at)?;
    }
    Ok(())
}

pub(in crate::control::agent) fn prepare_error(
    core: &Entity<Core>,
    error: PrepareError<ControlError>,
    cx: &AsyncApp,
) -> ControlError {
    match error {
        PrepareError::Guard(error) => error,
        PrepareError::Busy(busy) => core.read_with(cx, |c, _| busy_error(c, busy)),
        PrepareError::Takeover => ControlError::takeover(
            "the user took over while input was waiting. Inspect the display before trying again",
        ),
        PrepareError::ReleaseFailed => {
            ControlError::failed("could not release the previous press; no new input was sent")
        }
    }
}

struct DragCall<'a> {
    core: &'a Entity<Core>,
    connection: u64,
    id: crate::model::DisplayId,
    p: &'a Args<'a>,
    from: (f64, f64),
    to: (f64, f64),
    button: Button,
    modifiers: crate::keychord::Modifiers,
    /// For a drag that names its window.
    named: Option<NamedPress>,
}

impl DragCall<'_> {
    /// An error when the drag names a window and `window` isn't its.
    fn takes(&self, window: crate::model::WindowTarget) -> Result<(), ControlError> {
        let named = self.named.as_ref();
        named.map_or(Ok(()), |named| named.takes(window.window_id))
    }

    async fn queue(&self, why: &str, aim: Option<Aimed>, cx: &mut AsyncApp) -> Reply {
        queued_drag(
            self.core,
            self.connection,
            self.id,
            (self.from, Some(self.to)),
            self.modifiers,
            why,
            (aim, self.p),
            self.named.as_ref(),
            cx,
        )
        .await
    }

    async fn on_user_display(&self, binding: &DisplayBinding, cx: &mut AsyncApp) -> Acted {
        let (core, id, p, from, to, modifiers) = (
            self.core,
            self.id,
            self.p,
            self.from,
            self.to,
            self.modifiers,
        );
        let button = self.button;
        let (target_pid, (fx, fy)) = direct_point(core, binding, from, cx).await?;
        // Also reject dragging onto Agent Screen's own UI at enqueue time.
        let (_, (tx, ty)) = direct_point(core, binding, to, cx).await?;
        let button_tag = match button {
            Button::Left => "left",
            Button::Right => "right",
            Button::Middle => "middle",
        };
        Ok(queued_direct_input(
            core,
            self.connection,
            binding,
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
        .await)
    }

    async fn routed(
        &self,
        aim: Option<Aimed>,
        cx: &mut AsyncApp,
    ) -> Result<Option<Reply>, ControlError> {
        let (core, id, p, from, to, modifiers) = (
            self.core,
            self.id,
            self.p,
            self.from,
            self.to,
            self.modifiers,
        );
        // A drag on a title bar moves the window, which posted events
        // can't do.
        if let Some(grab) = title_bar_for(id, from, aim, cx).await {
            aimed_at(id, p, aim, from, cx).await?;
            self.takes(grab.target)?;
            show_pointer(core, id, to, false, cx);
            if !drag_to(grab, to, cx).await {
                return Err(ControlError::failed(
                    "the app would not let its window move",
                ));
            }
            return Ok(Some(reply(
                json!({ "movedWindow": true, "route": "placement" }),
            )));
        }
        let ends = off(cx, move || {
            let at = |p| crate::mac::input::window_at(p).map(|(w, _)| w);
            (at(from), at(to))
        })
        .await;
        if agent_screen_model::real_drag::between_windows(ends.0, ends.1) {
            let why = if !agent_screen_model::real_drag::within_app(ends.0, ends.1)
                || !matches!(web_route(from, cx).await, Route::Posted)
            {
                agent_screen_model::real_drag::BETWEEN_APPS
            } else {
                match self.sent(aim, cx).await? {
                    Dragged::Carried(Carried::Taken) => {
                        return Ok(Some(finished(id, Ok(json!({ "route": "posted" })))));
                    }
                    Dragged::Carried(Carried::Unseen) => {
                        return Err(ControlError::failed(agent_screen_model::real_drag::UNSEEN));
                    }
                    _ => agent_screen_model::real_drag::BETWEEN_WINDOWS,
                }
            };
            return Ok(Some(self.queue(why, aim, cx).await));
        }
        // A web page takes a drag through the app's DevTools pipe, or
        // not at all (#37, ADR 0010).
        let refused = match web_route(from, cx).await {
            Route::Pipe(page) => {
                aimed_at(id, p, aim, from, cx).await?;
                self.takes(page.window())?;
                let navigates = Some(numbers::Sent::Navigate);
                let _going = going_out(core, id, navigates, cx);
                let dragged = pipe_drag(core, id, page, (from, to), modifiers, (aim, p), cx).await;
                note_sent(core, id, &dragged, Some(numbers::Sent::Navigate), None, cx);
                return Ok(Some(dragged));
            }
            Route::Refused(app) => Some(app),
            Route::Unmapped(why) => return Err(unmapped(&why)),
            Route::Posted => None,
        };
        if let Some((target, _)) = off(cx, move || crate::mac::input::window_at(from)).await {
            // A slider's drag sets its value through accessibility.
            aimed_at(id, p, aim, from, cx).await?;
            self.takes(target)?;
            let forwarder = core.update(cx, |c, _| c.forwarder(id));
            let guard = forwarder.clone();
            let _going = going_out(core, id, Some(numbers::Sent::Navigate), cx);
            let changed = off(cx, move || {
                ax::drag_slider(target, from, to, || {
                    !guard.agent_stopped()
                        && windows::on_display(id).iter().any(|w| w.target == target)
                        && crate::mac::input::aimed_press_reaches(aim.map(|aim| aim.popup), from)
                })
            })
            .await;
            if !matches!(changed, Ok(false)) {
                note_sent(core, id, &Ok(()), Some(numbers::Sent::Navigate), None, cx);
            }
            if forwarder.agent_stopped() {
                return Err(ControlError::takeover(
                    "input stopped during slider routing; inspect its current value before retrying",
                ));
            }
            let changed = changed.map_err(ControlError::failed)?;
            if changed {
                show_pointer(core, id, to, false, cx);
                return Ok(Some(reply(json!({ "route": "accessibility" }))));
            }
        }
        if let Some(app) = refused {
            let why = devtools::refused_message(&app);
            return Ok(Some(self.queue(&why, aim, cx).await));
        }
        Ok(None)
    }

    async fn post(&self, aim: Option<Aimed>, cx: &mut AsyncApp) -> Acted {
        match self.sent(aim, cx).await? {
            Dragged::Carried(Carried::Refused) => {
                Err(ControlError::failed(agent_screen_model::real_drag::REFUSED))
            }
            Dragged::Carried(Carried::Unseen) => {
                Err(ControlError::failed(agent_screen_model::real_drag::UNSEEN))
            }
            _ => Ok(finished(self.id, Ok(json!({ "route": "posted" })))),
        }
    }

    /// Send the drag in the background: how it ended, when it reached a
    /// window and nothing stopped it.
    async fn sent(&self, aim: Option<Aimed>, cx: &mut AsyncApp) -> Result<Dragged, ControlError> {
        let (core, id, p, from, to, modifiers) = (
            self.core,
            self.id,
            self.p,
            self.from,
            self.to,
            self.modifiers,
        );
        shared_app::posted_press_allowed(from, "drag", cx).await?;
        let forwarder = show_pointer(core, id, from, true, cx);
        let _going = going_out(core, id, Some(numbers::Sent::Navigate), cx);
        let Ok(dragged) = forwarder
            .drag(
                from,
                to,
                modifiers,
                aim.map(|aim| aim.popup),
                self.named.as_ref().map(NamedPress::only),
            )
            .await
        else {
            return Err(popup_closed(id, p));
        };
        if dragged != Dragged::Nowhere {
            note_sent(core, id, &Ok(()), Some(numbers::Sent::Navigate), None, cx);
        }
        if dragged == Dragged::Nowhere && forwarder.agent_stopped() {
            return Err(stopped_input(id, "the drag", false));
        }
        let released = match dragged {
            Dragged::Stopped(at) => at,
            Dragged::Carried(Carried::Unkept) => from,
            _ => to,
        };
        show_pointer(core, id, released, false, cx);
        if matches!(dragged, Dragged::Stopped(_)) {
            return Err(ControlError::takeover(format!(
                "the user took over display {id} during the drag, which let go short of its target; near the start, the release may have acted on what it grabbed. Call wait_for_control to wait until they hand it back."
            )));
        }
        if dragged == Dragged::Carried(Carried::Unkept) {
            return Err(ControlError::failed(agent_screen_model::real_drag::UNKEPT));
        }
        if dragged == Dragged::Nowhere
            && let Some(busy) = app_busy(core, &forwarder, cx).await
        {
            return Err(busy);
        }
        if dragged == Dragged::Nowhere {
            self.named.as_ref().map_or(Ok(()), NamedPress::check)?;
            let (fx, fy) = super::super::wire::drag_origin_hint(p);
            return Err(ControlError::not_found(format!(
                "nothing at ({}, {}) to drag",
                crate::num::round_i64(fx),
                crate::num::round_i64(fy)
            )));
        }
        Ok(dragged)
    }
}

pub(in crate::control::agent) async fn mouse_button_action(
    core: &Entity<Core>,
    connection: u64,
    down: bool,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Acted {
    let id = input_display(core, p, cx).await?;
    let super::super::wire::MouseButtonParams {
        point: asked_point,
        modifiers,
        real_input,
    } = super::super::wire::mouse_button_params(p)?;
    let generation = live_generation(core, id, cx);
    // The pop-up the agent's screenshot showed where the press goes, if it
    // is aimed at one: no route presses anything else (#348).
    let aim = aimed_popup(p).filter(|_| down);
    let aimed = (aim, p);
    // Without a point the button acts where the Agent Pointer is. A press
    // aimed at a pop-up goes where `handle` looked for it.
    let bounds = cg::display_bounds(id);
    let point = match (aim, asked_point) {
        (Some(aim), _) => aim.at,
        (None, Some((x, y))) => global_in(core, id, x, y, bounds, cx)?,
        _ => pointer_point(core, id, cx)
            .ok_or_else(|| ControlError::invalid("no pointer position yet; give a coordinate"))?,
    };
    if down {
        outside_menu_bar(id, point)?;
        prepare_press(core, id, bounds, &[point], cx).await?;
        ensure_still_acting(core, id, generation, "before the press started", cx)?;
    }
    let grabbed = GRAB.with(|g| g.borrow_mut().remove(&id));
    if down && let Some(grab) = title_bar_for(id, point, aim, cx).await {
        aimed_at(id, p, aim, point, cx).await?;
        ensure_still_acting(core, id, generation, "while the press started", cx)?;
        show_pointer(core, id, point, true, cx);
        let window = grab.target.window_id;
        GRAB.with(|g| g.borrow_mut().insert(id, grab));
        return Ok(reply(json!({ "windowId": window })));
    }
    if !down && let Some(grab) = grabbed {
        show_pointer(core, id, point, false, cx);
        drag_to(grab, point, cx).await;
        return Ok(reply(json!({ "windowId": grab.target.window_id })));
    }
    if down {
        ensure_still_acting(core, id, generation, "before the press started", cx)?;
    }
    // A press in a web page goes through the app's DevTools pipe,
    // and so do the moves and the release after it (#37, ADR 0010).
    if let Some(drag) = HOLDS.with(|h| h.borrow_mut().remove(&id)) {
        if down {
            off(cx, move || drag.cancel()).await;
        } else {
            return release_pipe(core, id, point, drag, cx).await;
        }
    }
    if down && real_input {
        return Ok(queued_drag(
            core,
            connection,
            id,
            (point, None),
            modifiers,
            "Requested real-input press",
            aimed,
            None,
            cx,
        )
        .await);
    }
    if down {
        let press = PipePress {
            core,
            connection,
            id,
            p,
            point,
            modifiers,
            generation,
            aim,
        };
        if let Some(answer) = press.route(cx).await? {
            return Ok(answer);
        }
    }
    let forwarder = show_pointer(core, id, point, down, cx);
    let what = Some(numbers::Sent::Click(point));
    let _going = going_out(core, id, what, cx);
    let Ok((hit, busy)) = forwarder
        .button(point, down, modifiers, aim.map(|aim| aim.popup))
        .await
    else {
        return Err(popup_closed(id, p));
    };
    if let Some(window) = hit {
        note_sent(core, id, &Ok(()), what, Some(window.window_id), cx);
    }
    if hit.is_none()
        && let Some(busy) = busy
    {
        return Err(core.read_with(cx, |c, _| busy_error(c, busy)));
    }
    Ok(finished(
        id,
        match hit {
            Some(window) => Ok(json!({ "windowId": window.window_id })),
            None if down && forwarder_stopped(core, id, cx) => {
                Err(ControlError::takeover(format!(
                    "the user took over display {id}, so the press was not sent. Call wait_for_control to wait until they hand it back."
                )))
            }
            None if down => Err(ControlError::not_found(
                "nothing under the pointer to press on",
            )),
            None => Err(ControlError::invalid("the left button is not down")),
        },
    ))
}

async fn release_pipe(
    core: &Entity<Core>,
    id: crate::model::DisplayId,
    point: (f64, f64),
    drag: devtools::Drag,
    cx: &mut AsyncApp,
) -> Acted {
    show_pointer(core, id, point, false, cx);
    let window = drag.window();
    let what = Some(numbers::Sent::Click(point));
    let _going = going_out(core, id, what, cx);
    let released = off(cx, move || drag.release(point))
        .await
        .map_err(|e| ControlError::failed(format!("the release didn't reach the page: {e}")));
    note_sent(core, id, &released, what, Some(window), cx);
    released?;
    Ok(reply(json!({ "windowId": window })))
}

struct PipePress<'a> {
    core: &'a Entity<Core>,
    connection: u64,
    id: crate::model::DisplayId,
    p: &'a Args<'a>,
    point: (f64, f64),
    modifiers: crate::keychord::Modifiers,
    generation: Option<u64>,
    aim: Option<Aimed>,
}

impl PipePress<'_> {
    async fn route(&self, cx: &mut AsyncApp) -> Result<Option<Reply>, ControlError> {
        let (core, id, p, point, modifiers, generation, aim) = (
            self.core,
            self.id,
            self.p,
            self.point,
            self.modifiers,
            self.generation,
            self.aim,
        );
        let route = web_route(point, cx).await;
        ensure_still_acting(core, id, generation, "before the press was sent", cx)?;
        match route {
            Route::Pipe(page) => {
                aimed_at(id, p, aim, point, cx).await?;
                // Keys go to the window pressed, as after a click.
                let window = page.window();
                show_pointer(core, id, point, true, cx).focus(window).await;
                aimed_at(id, p, aim, point, cx).await?;
                ensure_still_acting(core, id, generation, "before the press was sent", cx)?;
                let window = window.window_id;
                let bits = modifier_bits(modifiers);
                let what = Some(numbers::Sent::Click(point));
                let _going = going_out(core, id, what, cx);
                let drag = off(cx, move || devtools::Drag::press(page, point, bits))
                    .await
                    .map_err(|e| {
                        ControlError::failed(format!("the press didn't reach the page: {e}"))
                    });
                note_sent(core, id, &drag, what, Some(window), cx);
                let drag = drag?;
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
                HOLDS.with(|h| h.borrow_mut().insert(id, drag));
                return Ok(Some(reply(json!({ "windowId": window }))));
            }
            Route::Unmapped(why) => return Err(unmapped(&why)),
            Route::Refused(app) => {
                return Ok(Some(
                    queued_drag(
                        core,
                        self.connection,
                        id,
                        (point, None),
                        modifiers,
                        &devtools::refused_message(&app),
                        (aim, p),
                        None,
                        cx,
                    )
                    .await,
                ));
            }
            Route::Posted => {}
        }
        shared_app::posted_press_allowed(point, "press", cx).await?;
        ensure_still_acting(core, id, generation, "before the press was sent", cx)?;
        Ok(None)
    }
}
