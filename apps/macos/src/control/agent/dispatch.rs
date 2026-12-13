//! Admits each control request and routes it to its domain handler.

use super::access::window_access;
use super::displays::changes::watch_for_changes;
use super::displays::lifetime::ended_error;
use super::displays::{create, end_display};
use super::elements::watch::{cancel_wait_for_change, wait_for_change};
use super::elements::{
    add_app_note_placed, element_action, element_operation, window_state_action,
};
use super::input::keyboard::{hold_key, key_action, type_action};
use super::input::mouse::{click_action, drag_action, mouse_button_action};
use super::input::{cursor_position, finish_arm, move_pointer, scroll};
use super::launch::launch_app;
use super::queue::input_queue_action;
use super::screenshot::{record_start, record_stop, screenshot, settle_screenshot};
use super::takeover::{
    agent_ready, answer_help, file_report, report_context, request_control, request_help,
    reset_permissions, wait_for_control, withdraw_control_request, withdraw_help,
};
use super::user_display::{
    DisplayBinding, is_user_display, live_user_display_guard, use_display, user_displays_off,
};
use super::windows::place::place_window_action;
use super::windows::{list_strays, list_windows, set_disposition};
use super::{Args, Params, needs_permissions, permitted, reply, usable};
use crate::control::server::cast;
use crate::control::server::{ControlError, Reply};
use crate::core::Core;
use crate::mac::cg;
use crate::model::{DisplayId, EndReason};
use gpui::{AsyncApp, Entity};
use serde_json::Value;
use std::ops::ControlFlow;

pub(super) async fn handle_one(
    core: Entity<Core>,
    connection: u64,
    method: &str,
    p: Params,
    cx: &mut AsyncApp,
) -> Reply {
    let p = Args(&p);
    // A phone has its own access rules and needs no Mac permission.
    if method == "useDisplay" && p.string("phone").is_some() {
        return crate::control::phone::use_phone(&core, connection, &p, cx)
            .await
            .and_then(reply);
    }
    // A setting that is off answers before any permission prompt.
    if method == "useDisplay" && !crate::autonomy::user_displays() {
        return Err(user_displays_off());
    }
    admit(&core, connection, method, &p, cx).await?;
    let (acting, acting_user) = match before_action(&core, connection, method, &p, cx).await {
        ControlFlow::Break(reply) => return reply,
        ControlFlow::Continue(acting) => acting,
    };
    let refresh_acted = || {
        if !acting_user && let Some(id) = acting {
            crate::mac::catch::agent_acted(id);
        }
    };
    if let Some(reply) = route_acting(&core, connection, method, &p, refresh_acted, cx).await {
        return reply;
    }
    let result = route_plain(&core, connection, method, &p, cx).await;
    refresh_acted();
    result.and_then(reply)
}

/// Admit the request: permissions, the screen lock, and the display it
/// names being the one it meant.
async fn admit(
    core: &Entity<Core>,
    connection: u64,
    method: &str,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    let scoped_display = (!matches!(method, "createDisplay" | "useDisplay")
        && !method.starts_with("debug"))
    .then(|| p.int("displayId"))
    .flatten()
    .map(cast::display_id);
    // Capture the display's kind, lifetime, owner session, ended state, and any
    // recorded ending BEFORE any async wait (permissions or screen-lock check)
    // so a detach, dismissal, or handle reuse during that wait never binds a
    // stale request to a newer lifetime or loses the owner / close reason.
    let initial_binding = scoped_display.map(|id| {
        let (binding, ending) = core.read_with(cx, |c, _| {
            let binding = c.displays.get(id).map(|d| DisplayBinding {
                id,
                kind: d.kind,
                lifetime: d.lifetime,
                session: d.owner.as_ref().map(|o| o.session_key.clone()),
                ended: d.ended,
            });
            let ending = if binding.is_none() {
                c.displays.endings.get(id).cloned()
            } else {
                None
            };
            (binding, ending)
        });
        (id, binding, ending)
    });
    if needs_permissions(method) {
        permitted(cx).await?;
        if cx
            .background_executor()
            .spawn(async { cg::screen_locked() })
            .await
        {
            return Err(ControlError::with_code(
                "locked",
                "The Mac's screen is locked, so macOS blocks input and screenshots on \
                 every display. Wait and retry after the user unlocks it, or call \
                 request_help to ask for them.",
            ));
        }
        if let Some((id, binding, initial_ending)) = &initial_binding {
            check_binding(
                core,
                connection,
                p,
                *id,
                binding.as_ref(),
                initial_ending.as_ref(),
                cx,
            )?;
        }
    }
    if !matches!(method, "createDisplay" | "useDisplay")
        && !method.starts_with("debug")
        && let Some(id) = p.int("displayId")
    {
        let id = cast::display_id(id);
        usable(core, connection, p, id, method, cx)?;
        if let Some(op) = agent_screen_model::display_policy::ControlOp::from_method(method)
            && let Some(kind) = core.read_with(cx, |c, _| c.displays.get(id).map(|d| d.kind))
            && let Err(reason) = agent_screen_model::display_policy::admit(kind, op)
        {
            return Err(ControlError::invalid(reason));
        }
    }
    Ok(())
}

/// The display was created, ended or reused between the request arriving
/// and its permissions clearing: refuse a request bound to another lifetime.
fn check_binding(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    id: DisplayId,
    binding: Option<&DisplayBinding>,
    initial_ending: Option<&agent_screen_model::ended::Ending>,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    if let Some(binding) = binding {
        let named = p.string("sessionKey").filter(|k| !k.is_empty());
        let (unchanged, own, reason) = core.read_with(cx, |c, _| {
            let mine = named.as_ref().or_else(|| c.sessions.get(&connection));
            let own = mine.is_some() && binding.session.as_ref() == mine;
            let unchanged = c.displays.get(binding.id).is_some_and(|d| {
                d.kind == binding.kind
                    && d.lifetime == binding.lifetime
                    && d.ended == binding.ended
                    && d.owner.as_ref().map(|o| o.session_key.as_str())
                        == binding.session.as_deref()
            });
            let reason = binding
                .ended
                .or_else(|| {
                    c.displays
                        .ended_reason_for_lifetime(binding.id, binding.lifetime)
                })
                .unwrap_or(EndReason::Finished);
            (unchanged, own, reason)
        });
        if !unchanged {
            return Err(ended_error(binding.id, binding.kind, reason, own));
        }
        if own && binding.ended.is_none() && binding.kind == crate::model::DisplayKind::User {
            live_user_display_guard(core, binding, cx)?;
        }
    } else {
        // The display was not attached/created when the request arrived.
        let named = p.string("sessionKey").filter(|k| !k.is_empty());
        let (exists_now, own_ending) = core.read_with(cx, |c, _| {
            let exists = c.displays.get(id).is_some();
            let mine = named.as_ref().or_else(|| c.sessions.get(&connection));
            let own =
                initial_ending.is_some_and(|e| mine.is_some() && e.session_key.as_ref() == mine);
            (exists, own)
        });
        if let Some(ending) = initial_ending {
            return Err(ended_error(id, ending.kind, ending.reason, own_ending));
        }
        if exists_now {
            return Err(ControlError::not_found(format!(
                "display {id} was not active when this request arrived"
            )));
        }
    }
    Ok(())
}

/// What a request does to the agent's display before its method runs. A
/// replay of a queued request answers here.
async fn before_action(
    core: &Entity<Core>,
    connection: u64,
    method: &str,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> ControlFlow<Reply, (Option<DisplayId>, bool)> {
    // A window an app makes right after the agent drives the display is
    // the agent's; the kept catches go by this.
    let acting = matches!(
        method,
        "click"
            | "mouseDown"
            | "mouseUp"
            | "move"
            | "drag"
            | "scroll"
            | "type"
            | "key"
            | "holdKey"
            | "elementAction"
            | "launchApp"
    )
    .then(|| p.int("displayId"))
    .flatten()
    .map(cast::display_id);
    let acting_user = acting.is_some_and(|id| is_user_display(core, id, cx));
    // The same action again after input_pending: it waits on the queued front
    // request, or reads what came of it, and never sends input twice.
    if !acting_user
        && matches!(method, "elementAction" | "click" | "key" | "type")
        && let Some(id) = acting
    {
        let op = if method == "elementAction" {
            element_operation(p)
        } else {
            crate::control::front_queue::operation(method, p)
        };
        if let Some(reply) =
            crate::control::front_queue::rejoin(core, connection, id, &op, p, cx).await
        {
            return ControlFlow::Break(reply);
        }
    }
    if !acting_user && let Some(id) = acting {
        crate::mac::catch::agent_acted(id);
        if method != "launchApp" {
            watch_for_changes(core, id, cx);
        }
        // A newer action of the agent replaces its queued front request
        // (ADR 0013); click, type and key do so as they go in.
        if matches!(
            method,
            "mouseDown" | "mouseUp" | "drag" | "scroll" | "holdKey" | "elementAction"
        ) {
            crate::control::front_queue::replaced_by(core, connection, id, cx);
        }
    }
    // A queued key or type checks no target: a window launched or placed
    // since could take it, so these replace the queued request too.
    if matches!(method, "launchApp" | "placeWindow")
        && let Some(id) = p.int("displayId")
        && !is_user_display(core, cast::display_id(id), cx)
    {
        crate::control::front_queue::replaced_by(core, connection, cast::display_id(id), cx);
    }
    ControlFlow::Continue((acting, acting_user))
}

/// The methods that act on the display and answer for themselves: they
/// refresh what the agent acted on whatever the outcome. `None` for the
/// others.
async fn route_acting(
    core: &Entity<Core>,
    connection: u64,
    method: &str,
    p: &Args<'_>,
    refresh_acted: impl Fn(),
    cx: &mut AsyncApp,
) -> Option<Reply> {
    Some(match method {
        "click" | "type" | "key" => {
            let first = match method {
                "click" => click_action(core, connection, p, cx).await,
                "type" => type_action(core, connection, p, cx).await,
                _ => key_action(core, connection, p, cx).await,
            };
            let first = finish_arm(first, refresh_acted);
            crate::control::front_queue::queue_if_blocked(
                core, connection, method, p, first, None, cx,
            )
            .await
        }
        "move" => finish_arm(move_pointer(core, connection, p, cx).await, refresh_acted),
        "drag" => finish_arm(drag_action(core, connection, p, cx).await, refresh_acted),
        "mouseDown" | "mouseUp" => finish_arm(
            mouse_button_action(core, connection, method == "mouseDown", p, cx).await,
            refresh_acted,
        ),
        "scroll" => finish_arm(scroll(core, connection, p, cx).await, refresh_acted),
        "holdKey" => finish_arm(hold_key(core, connection, p, cx).await, refresh_acted),
        "placeWindow" => match place_window_action(core, p, cx).await {
            Ok(mut reply) => {
                add_app_note_placed(&mut reply, cx).await;
                Ok(reply)
            }
            Err(e) => Err(e),
        },
        "elementAction" => finish_arm(element_action(core, connection, p, cx).await, refresh_acted),
        _ => return None,
    })
}

/// The methods whose answer is a value; the caller refreshes what the
/// agent acted on.
async fn route_plain(
    core: &Entity<Core>,
    connection: u64,
    method: &str,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    match method {
        // App Notes (ADR 0037): Settings shows them, so a change redraws it.
        m if crate::control::app_notes::handles(m) => app_notes(core, m, p, cx),
        "useDisplay" => use_display(core, connection, p, cx).await,
        "createDisplay" => create(core, connection, p, cx).await,
        "endDisplay" => end_display(core, p, cx).await,
        "recordStart" => record_start(core, p, cx).await,
        "recordStop" => record_stop(core, p, cx).await,
        "settle" => settle_screenshot(core, p, cx).await,
        "screenshot" => screenshot(core, p, cx).await,
        "inputQueue" => input_queue_action(core, connection, p, cx).await,
        "cursorPosition" => cursor_position(core, p, cx).await,
        "listWindows" if p.flag("strays") => list_strays(core, p, cx).await,
        "listWindows" => list_windows(core, p, cx).await,
        "setDisposition" => set_disposition(core, p, cx).await,
        "windowState" => window_state_action(core, p, cx).await,
        "waitForChange" => wait_for_change(core, connection, p, cx).await,
        "cancelWaitForChange" => cancel_wait_for_change(connection, p),
        "launchApp" => launch_app(core, p, cx).await,
        other => route_help(core, connection, other, p, cx).await,
    }
}

/// The methods about reports, help and control requests, then the test hooks.
async fn route_help(
    core: &Entity<Core>,
    connection: u64,
    method: &str,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    match method {
        "reportContext" => report_context(core, p, cx).await,
        "fileReport" => file_report(p, cx).await,
        "resetPermissions" => reset_permissions(p, cx).await,
        "agentReady" => Ok(agent_ready(p, cx)),
        "requestHelp" => request_help(core, p, cx).await,
        "withdrawHelp" => withdraw_help(core, p, cx),
        "answerHelp" => answer_help(core, p, cx),
        "requestControl" => request_control(core, p, cx),
        "windowAccess" => window_access(core, p, cx).await,
        "withdrawControlRequest" => withdraw_control_request(core, p, cx),
        "waitForControl" => wait_for_control(core, p, cx).await,
        other => debug_or_unknown(core, connection, other, p, cx).await,
    }
}

fn app_notes(
    core: &Entity<Core>,
    method: &str,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let (reply, changed) = crate::control::app_notes::handle(method, p)?;
    if changed {
        core.update(cx, |_, cx| cx.notify());
    }
    Ok(reply)
}

/// The test hooks, which answer only when they are on.
async fn debug_or_unknown(
    core: &Entity<Core>,
    connection: u64,
    method: &str,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    match crate::control::debug::handle(core, connection, method, p, cx).await {
        Some(result) => result,
        None => Err(ControlError::invalid(format!("unknown method {method}"))),
    }
}
