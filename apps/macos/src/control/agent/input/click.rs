//! The `click` action.

use super::super::displays::lifetime::ended_during_lifetime_in;
use super::super::elements::stale::Gate;
use super::super::queue::gestures::{queued_click, real_click_button};
use super::super::user_display::{
    DisplayBinding, display_binding, hit_user_display_at, live_user_display_guard,
    queued_direct_input,
};
use super::super::wire::own_windows;
use super::super::{Args, reply};
use super::drag_route::modifier_bits;
use super::keyboard::app_busy;
use super::popups::{Aimed, aimed_at, aimed_popup, forget_shown, popup_closed};
use super::{
    Arm, RunStop, check_pointer_bounds, foreign_point_error, going_out, guard_agent_point,
    guard_prompt_point, note_sent, outside_menu_bar, show_pointer, stopped_input,
    target_with_bounds,
};
use crate::control::server::ControlError;
use crate::control::shared_app::Beside;
use crate::control::{off, shared_app};
use crate::core::Core;
use crate::mac::input::{Admit, AgentClickRoute, Button};
use crate::mac::{ax, cg};
use crate::numbers::Sent;
use agent_screen_model::real_click;
use agent_screen_model::shared_app::{ClickEnd, Front, bound_click_reaches};
use gpui::{AsyncApp, Entity};
use serde_json::json;

pub(in crate::control::agent) async fn click_action(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    named: Option<ax::Named>,
    stop: Option<&RunStop>,
    cx: &mut AsyncApp,
) -> Result<Arm, ControlError> {
    let (id, point, bounds) = target_with_bounds(core, p, cx).await?;
    let initial = core.read_with(cx, |c, _| c.displays.get(id).map(|d| (d.kind, d.lifetime)));
    let super::super::wire::ClickParams {
        button,
        modifiers,
        count,
        real_input,
    } = super::super::wire::click_params(p)?;
    let binding = display_binding(core, id, cx);
    let mut call = ClickCall {
        core,
        connection,
        id,
        p,
        point,
        button,
        count,
        modifiers,
        initial,
        forwarder: None,
        gate: None,
    };
    if binding.kind == crate::model::DisplayKind::User {
        return call.on_user_display(&binding, cx).await;
    }
    outside_menu_bar(id, point)?;
    // A User Display's click goes through the Input Queue: only an Agent
    // Display's needs the forwarder and its threads.
    let (forwarder, traffic) = core.update(cx, |c, _| (c.forwarder(id), c.traffic(id)));
    let forwarder = forwarder.for_run(stop);
    call.gate = named.map(|named| {
        let epoch = forwarder.takeover_epoch();
        Gate::new(named, id, "the click", forwarder.clone(), epoch, traffic).at(point)
    });
    call.forwarder = Some(forwarder);
    let forwarder = call.forwarder()?;
    let route = forwarder
        .prepare_click(real_input)
        .await
        .map_err(|error| super::mouse::prepare_error(core, error, cx))?;
    // Waiting for the previous release can outlast this display or a Takeover.
    call.still_acting(cx)?;
    check_pointer_bounds(bounds, cg::display_bounds(id), point)?;
    // The pop-up the agent's screenshot showed at the point, if the click
    // is aimed at one: no press goes anywhere else (#348).
    let aim = aimed_popup(p);
    // The agent saw a background click have no effect and asks for
    // the user's pointer (ADR 0013, "Clicks"). Nothing goes out on
    // the background route meanwhile.
    if route == AgentClickRoute::RealInput {
        return call.queue_real(aim, cx).await;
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
            return Err(ControlError::failed(UNQUEUED_CLICK_WINDOW_MOVED));
        }
        bound_to = host;
    }
    // The routes below may pick a field or press before the posted click's
    // own last look.
    let _going = if let Some(gate) = call.gate.clone() {
        off(cx, move || {
            gate.open();
            gate.check()
        })
        .await?;
        None
    } else {
        going_out(core, id, Some(Sent::Click(point)), cx)
    };
    // A bound click is checked against the user's focus by its host
    // window, so a hosted panel waits beside the user's window too.
    let front_target = match own {
        Some(_) => bound_to,
        None => hit_window.map(|(t, _)| t),
    };
    if let Some(target) = front_target
        && let Some(arm) = call.beside_user_window(target, cx).await?
    {
        return Ok(arm);
    }
    call.post(hit_window, own, bound_to, aim, cx).await
}

const UNQUEUED_CLICK_WINDOW_MOVED: &str = "the element's window is no longer at its center, as when it moved or another window covers it, so the queued click was not sent. Take a screenshot and get_window_state before you act again";

struct ClickCall<'a> {
    core: &'a Entity<Core>,
    connection: u64,
    id: crate::model::DisplayId,
    p: &'a Args<'a>,
    point: (f64, f64),
    button: Button,
    count: i64,
    modifiers: crate::keychord::Modifiers,
    initial: Option<(crate::model::DisplayKind, u64)>,
    /// Set once the click is known to post on an Agent Display.
    forwarder: Option<crate::mac::input::Forwarder>,
    /// For a click an element action waits as: asked as it goes out.
    gate: Option<Gate>,
}

impl ClickCall<'_> {
    fn ensure_same_live(&self, cx: &AsyncApp) -> Result<(), ControlError> {
        let (id, initial) = (self.id, self.initial);
        self.core.read_with(cx, |c, _| {
            if initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
                Ok(())
            } else {
                Err(ended_during_lifetime_in(c, id, initial))
            }
        })
    }

    fn forwarder(&self) -> Result<&crate::mac::input::Forwarder, ControlError> {
        self.forwarder
            .as_ref()
            .ok_or_else(|| ControlError::failed("the click has no input route on this display"))
    }

    fn admit(&self) -> Option<Admit> {
        self.gate.as_ref().map(Gate::admit)
    }

    /// The error of a click its element's last look held back.
    fn admitted(&self) -> Result<(), ControlError> {
        self.gate.as_ref().map_or(Ok(()), Gate::check)
    }

    fn still_acting(&self, cx: &AsyncApp) -> Result<(), ControlError> {
        self.ensure_same_live(cx)?;
        if self.forwarder()?.agent_stopped() {
            return Err(stopped_input(self.id, "the click", false));
        }
        Ok(())
    }

    async fn on_user_display(
        &self,
        binding: &DisplayBinding,
        cx: &mut AsyncApp,
    ) -> Result<Arm, ControlError> {
        let (core, id, p, point, count, modifiers) = (
            self.core,
            self.id,
            self.p,
            self.point,
            self.count,
            self.modifiers,
        );
        live_user_display_guard(core, binding, cx)?;
        let click =
            real_click::Click::new(real_click_button(self.button), count).ok_or_else(|| {
                ControlError::invalid(
                    "a click on a physical display presses its button one to three times",
                )
            })?;
        let target_pid = hit_user_display_at(point, cx).await?;
        let area = cg::display_bounds(id);
        let (x, y) = real_click::display_point(point, area);
        let verb = super::super::queue::gestures::click_verb_label(click.verb());
        Ok(Arm::Early(
            queued_direct_input(
                core,
                self.connection,
                binding,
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
        ))
    }

    async fn queue_real(&self, aim: Option<Aimed>, cx: &mut AsyncApp) -> Result<Arm, ControlError> {
        let (core, id, point, modifiers) = (self.core, self.id, self.point, self.modifiers);
        guard_agent_point(core, id, point, cx).await?;
        let pressed = real_click_button(self.button);
        let click = real_click::Click::new(pressed, self.count).ok_or_else(|| {
            ControlError::invalid(
                "a click with the user's pointer presses its button one to three times",
            )
        })?;
        if !click.supported_on_agent_display(modifiers.control) {
            return Err(ControlError::invalid(real_click::UNSUPPORTED_CLICK));
        }
        Ok(Arm::Early(
            queued_click(
                core,
                self.connection,
                id,
                self.initial,
                point,
                click,
                modifiers,
                aim,
                None,
                self.p,
                cx,
            )
            .await,
        ))
    }

    fn landed_in<T>(
        &self,
        window: crate::model::WindowTarget,
        ended: &Result<T, ControlError>,
        cx: &mut AsyncApp,
    ) {
        let what = Some(Sent::Click(self.point));
        note_sent(self.core, self.id, ended, what, Some(window.window_id), cx);
    }

    async fn beside_user_window(
        &self,
        target: crate::model::WindowTarget,
        cx: &mut AsyncApp,
    ) -> Result<Option<Arm>, ControlError> {
        let (core, id, point, count) = (self.core, self.id, self.point, self.count);
        let plain = self.modifiers == crate::keychord::Modifiers::default();
        let left = self.button == Button::Left;
        let forwarder = self.forwarder()?;
        let (front, focused) = shared_app::front(target, cx).await;
        // With focus unknown, only an app with a window on the
        // user's screens may have theirs focused.
        let shared = front
            .shared(front == Front::FocusUnknown && shared_app::user_window(target.pid, cx).await);
        match (front, focused) {
            (Front::OtherFocused, Some(focused)) => {
                self.still_acting(cx)?;
                // Keys go to this window from now on, as after a
                // click. The app is in front, so this sends no
                // focus record.
                let _ = show_pointer(core, id, point, true, cx);
                forwarder.focus(target).await;
                self.still_acting(cx)?;
                let beside = Beside::users_window(target, focused);
                let clicked = shared_app::click(
                    core,
                    id,
                    self.initial,
                    point,
                    beside,
                    left,
                    count,
                    !plain,
                    forwarder,
                    self.admit(),
                    cx,
                )
                .await;
                self.admitted()?;
                self.landed_in(target, &clicked, cx);
                Ok(Some(Arm::Early(clicked.and_then(reply))))
            }
            // The user's window may have focus: no focus record,
            // and nothing posted (#110).
            _ if shared => {
                self.still_acting(cx)?;
                let _ = show_pointer(core, id, point, true, cx);
                let clicked = shared_app::click_unverified(
                    core,
                    id,
                    self.initial,
                    point,
                    target,
                    left,
                    count,
                    !plain,
                    forwarder,
                    self.admit(),
                    cx,
                )
                .await;
                self.admitted()?;
                self.landed_in(target, &clicked, cx);
                Ok(Some(Arm::Early(clicked.and_then(reply))))
            }
            _ => Ok(None),
        }
    }

    async fn post(
        &self,
        hit_window: Option<(crate::model::WindowTarget, crate::model::Rect)>,
        own: Option<Vec<u32>>,
        bound_to: Option<crate::model::WindowTarget>,
        aim: Option<Aimed>,
        cx: &mut AsyncApp,
    ) -> Result<Arm, ControlError> {
        let (core, id, point, count, p) = (self.core, self.id, self.point, self.count, self.p);
        let forwarder = self.forwarder()?;
        self.still_acting(cx)?;
        let _ = show_pointer(core, id, point, true, cx);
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
                self.button,
                count,
                self.modifiers,
                own,
                check_front,
                aim.map(|aim| aim.window),
                self.admit(),
            )
            .await;
        let (hit, stopped) = (clicked.hit, clicked.stopped);
        if let Some(window) = hit {
            self.landed_in(window, &Ok(()), cx);
        }
        if let Some(watching) = watching {
            if hit.is_some() && !stopped && clicked.end() == ClickEnd::Sent {
                watching.sent();
            } else {
                watching.forget();
            }
        }
        if hit.is_none() && !stopped {
            self.admitted()?;
        }
        if hit.is_none()
            && !stopped
            && let Some(busy) = app_busy(core, forwarder, cx).await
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
                    return Err(ControlError::failed(UNQUEUED_CLICK_WINDOW_MOVED));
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
        Ok(Arm::Finish(if let Some(window) = hit {
            Ok(json!({ "windowId": window.window_id }))
        } else {
            let (x, y) = super::super::wire::point_hint(p);
            Err(ControlError::not_found(format!(
                "nothing at ({}, {}): no window there to click",
                crate::num::round_i64(x),
                crate::num::round_i64(y)
            ))
            .with_sent(false))
        }))
    }
}
