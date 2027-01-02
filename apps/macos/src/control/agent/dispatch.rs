//! Admits each control request and routes it to its domain handler.

use super::access::window_access;
use super::displays::changes::watch_for_changes;
use super::displays::finish::finish_display;
use super::displays::lifetime::{acting_display, ended_error};
use super::displays::{create, end_display};
use super::elements::watch::wait_for_change;
use super::elements::{add_app_note_placed, element_action, window_state_action};
use super::input::hold_key::hold_key;
use super::input::keyboard::{key_action, type_action};
use super::input::mouse::{click_action, drag_action, mouse_button_action};
use super::input::{
    Acted, check_pointer_bounds, cursor_position, ensure_still_acting, global, live_generation,
    move_pointer, scroll,
};
use super::launch::launch_app;
use super::queue::input_queue_action;
use super::screenshot::{record_start, record_stop, screenshot, settle_screenshot};
use super::takeover::{
    agent_ready, answer_help, file_report, report_context, request_control, request_help,
    reset_permissions, wait_for_control, withdraw_control_request, withdraw_help,
};
use super::user_display::{DisplayBinding, is_user_display, use_display, user_displays_off};
use super::windows::place::place_window_action;
use super::windows::{list_strays, list_windows, own_window, set_disposition};
use super::{Args, CallMeta, Params, needs_permissions, permitted, reply, usable, waits, wire};
use crate::control::off;
use crate::control::server::cast::id32;
use crate::control::server::{ControlError, Reply};
use crate::core::Core;
use crate::mac::{cg, windows};
use crate::model::{DisplayId, EndReason};
use agent_screen_mcp::protocol::ControlMethod;
use agent_screen_model::input_queue::FrontMethod;
use gpui::{AsyncApp, Entity};
use serde_json::Value;
use std::ops::ControlFlow;
use tracing::Instrument as _;

pub(super) async fn handle_one(
    core: &Entity<Core>,
    connection: u64,
    method: &str,
    call: &CallMeta,
    p: &Params,
    cx: &mut AsyncApp,
) -> Reply {
    let display_id = call.shown;
    let span = tracing::debug_span!(
        "control.dispatch",
        connection,
        method = ControlMethod::log_label(method),
        display_id
    );
    let out = handle_one_inner(core, connection, method, call, p, cx)
        .instrument(span.clone())
        .await;
    span.in_scope(|| {
        tracing::debug!(
            ok = out.is_ok(),
            error_code = out.as_ref().err().map(|e| e.code),
            "control dispatch finished"
        );
    });
    out
}

async fn handle_one_inner(
    core: &Entity<Core>,
    connection: u64,
    method: &str,
    call: &CallMeta,
    p: &Params,
    cx: &mut AsyncApp,
) -> Reply {
    let args = Args::new(p);
    let parsed = call.method;
    // A phone has its own access rules and needs no Mac permission.
    if parsed == Some(ControlMethod::UseDisplay) && wire::has_phone_arg(&args) {
        return crate::control::phone::use_phone(core, connection, &args, cx)
            .await
            .and_then(reply);
    }
    // A setting that is off answers before any permission prompt.
    if parsed == Some(ControlMethod::UseDisplay) && !crate::autonomy::user_displays() {
        return Err(user_displays_off());
    }
    admit(core, connection, method, call, &args, cx).await?;
    let acting = match before_action(core, connection, call, &args, cx).await {
        ControlFlow::Break(reply) => return reply,
        ControlFlow::Continue(acting) => acting,
    };
    if let Some(m) = parsed
        && let Some(reply) = route_acting(core, connection, m, &args, cx).await
    {
        return reply;
    }
    let result = match parsed {
        Some(m) => route_plain(core, connection, m, &args, cx).await,
        None => debug_or_unknown(core, connection, method, p, cx).await,
    };
    if let Some(id) = acting {
        crate::mac::catch::agent_acted(id);
    }
    result.and_then(reply)
}

async fn admit(
    core: &Entity<Core>,
    connection: u64,
    method: &str,
    call: &CallMeta,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    let parsed = call.method;
    let scoped_display = call.shown.filter(|_| {
        !parsed.is_some_and(ControlMethod::is_display_creation) && !method.starts_with("debug")
    });
    if needs_permissions(method, parsed) {
        let initial = scoped_display.map(|id| {
            core.read_with(cx, |c, _| {
                let binding = c.displays.get(id).map(|d| DisplayBinding::capture(id, d));
                let ending = if binding.is_none() {
                    c.displays.endings.get(id).cloned()
                } else {
                    None
                };
                (id, binding, ending)
            })
        });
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
        if let Some((id, binding, ending)) = initial {
            check_binding(
                core,
                connection,
                p,
                id,
                binding.as_ref(),
                ending.as_ref(),
                cx,
            )?;
        }
    }
    if let Some(id) = scoped_display {
        usable(core, connection, p, id, parsed, cx)?;
        if let Some(method) = parsed
            && let Some(kind) = core.read_with(cx, |c, _| c.displays.get(id).map(|d| d.kind))
            && let Err(reason) = agent_screen_model::display_policy::admit(kind, method)
        {
            return Err(ControlError::invalid(reason));
        }
    }
    Ok(())
}

fn check_binding(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    id: DisplayId,
    binding: Option<&DisplayBinding>,
    initial_ending: Option<&agent_screen_model::ended::Ending>,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    let named = wire::session_key_arg(p);
    core.read_with(cx, |c, _| {
        let mine = named.as_ref().or_else(|| c.sessions.get(&connection));
        let own = |owner: Option<&String>| mine.is_some() && owner == mine;
        let now = c.displays.get(id);
        let Some(binding) = binding else {
            if let Some(e) = initial_ending {
                return Err(ended_error(
                    id,
                    e.kind,
                    e.reason,
                    own(e.session_key.as_ref()),
                ));
            }
            return if now.is_some() {
                Err(ControlError::not_found(format!(
                    "display {id} was not active when this request arrived"
                )))
            } else {
                Ok(())
            };
        };
        let owned = own(binding.session.as_ref());
        if now.map(|d| DisplayBinding::capture(id, d)).as_ref() != Some(binding) {
            let reason = binding
                .ended
                .or_else(|| c.displays.ended_reason_for_lifetime(id, binding.lifetime))
                .unwrap_or(EndReason::Finished);
            return Err(ended_error(id, binding.kind, reason, owned));
        }
        if owned && binding.ended.is_none() && binding.kind == crate::model::DisplayKind::User {
            super::user_display::live_user_display_guard_in(c, binding)?;
        }
        Ok(())
    })
}

async fn before_action(
    core: &Entity<Core>,
    connection: u64,
    call: &CallMeta,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> ControlFlow<Reply, Option<DisplayId>> {
    let (Some(id), Some(m)) = (call.shown, call.effects) else {
        return ControlFlow::Continue(None);
    };
    if (!m.is_acting() && !m.replaces_front_queue_on_window_move()) || is_user_display(core, id, cx)
    {
        return ControlFlow::Continue(None);
    }
    if m.rejoins_front_queue() {
        let op = if m == ControlMethod::ElementAction {
            wire::element_operation(p)
        } else {
            wire::front_queue_operation(m, p)
        };
        if let Some(reply) =
            crate::control::front_queue::rejoin(core, connection, id, &op, p, cx).await
        {
            return ControlFlow::Break(reply);
        }
    }
    if m.replaces_front_queue_on_start() || m.replaces_front_queue_on_window_move() {
        crate::control::front_queue::replaced_by(core, connection, id, cx);
    }
    if !m.is_acting() {
        return ControlFlow::Continue(None);
    }
    crate::mac::catch::agent_acted(id);
    if m != ControlMethod::LaunchApp {
        watch_for_changes(core, id, cx);
        // A button goes down and up where the Agent Pointer is, in no window
        // the call names.
        let names_window = !matches!(m, ControlMethod::MouseDown | ControlMethod::MouseUp)
            && !wire::reads_element(p);
        if let Some(window) = wire::window_id_arg(p).filter(|_| names_window)
            && let Err(error) = bring_forward(core, id, id32(window), p, cx).await
        {
            return ControlFlow::Break(Err(error));
        }
    }
    ControlFlow::Continue(Some(id))
}

/// Uncovers the window an action names, as others share the display. Refuses
/// a pointer action that could reach another window.
async fn bring_forward(
    core: &Entity<Core>,
    id: DisplayId,
    window: u32,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    acting_display(core, p, cx)?;
    let generation = live_generation(core, id, cx);
    let forwarder = core.update(cx, |c, _| c.forwarder(id));
    let epoch = forwarder.takeover_epoch();
    let same_epoch = {
        let forwarder = forwarder.clone();
        move || forwarder.takeover_epoch() == epoch
    };
    let acting = {
        let (same_epoch, forwarder) = (same_epoch.clone(), forwarder.clone());
        move || !forwarder.agent_stopped() && same_epoch()
    };
    let bounds = cg::display_bounds(id);
    let point = match wire::pointer_start(p) {
        Some((x, y)) => Some(global(core, id, x, y, cx)?),
        None => None,
    };
    let refusal = off(cx, move || {
        let find = || crate::mac::input::window_in(window, cg::display_bounds(id));
        let in_order = find().is_none_or(|target| {
            windows::bring_forward_if(target, id, &forwarder, acting)
        });
        let point = point?;
        // The raise waits on the app, and the window may close or go home
        // meanwhile.
        let Some(target) = find() else {
            return Some(format!("window {window} is no longer on display {id}"));
        };
        if let Some(over) = crate::mac::input::other_app_at(point, target.pid) {
            return Some(format!(
                "window {over} of another app covers that point of window {window} and could not go behind it. Move or close window {over}, or act on an element of window {window} instead"
            ));
        }
        if let Some(over) = windows::sibling_over(point, target, id) {
            return Some(format!(
                "window {over} of the same app covers that point of window {window} and could not go behind it. Move or close window {over}, or act on an element of window {window} instead. If you mean window {over}, name that one"
            ));
        }
        (!in_order).then(|| {
            format!("the windows of window {window}'s app did not come forward in their order. Look at the window again")
        })
    })
    .await;
    // Whatever was asked before a Takeover or the display's end is off, even
    // if the user has handed it back or it is another's by now.
    ensure_still_acting(core, id, generation, "before the action", cx)?;
    if let Some(point) = point {
        check_pointer_bounds(bounds, cg::display_bounds(id), point)?;
    }
    if !same_epoch() {
        return Err(ControlError::takeover(format!(
            "the user took over display {id} meanwhile and handed it back; nothing was sent. Look at the display again before you act."
        )));
    }
    match refusal {
        Some(why) => Err(ControlError::failed(format!("nothing was sent: {why}")).with_sent(false)),
        None => Ok(()),
    }
}

fn flat(acted: Acted) -> Reply {
    acted?
}

async fn route_acting(
    core: &Entity<Core>,
    connection: u64,
    method: ControlMethod,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Option<Reply> {
    if let Some(front_method) = method.front_method() {
        let first = match front_method {
            FrontMethod::Click => click_action(core, connection, p, None, None, cx).await,
            FrontMethod::Type => type_action(core, connection, p, None, cx).await,
            FrontMethod::Key => key_action(core, connection, p, None, cx).await,
        };
        return Some(
            crate::control::front_queue::queue_if_blocked(
                core,
                connection,
                front_method,
                p,
                flat(first),
                None,
                cx,
            )
            .await,
        );
    }
    Some(match method {
        ControlMethod::Move => flat(move_pointer(core, connection, p, cx).await),
        ControlMethod::Drag => flat(drag_action(core, connection, p, cx).await),
        ControlMethod::MouseDown | ControlMethod::MouseUp => flat(
            mouse_button_action(core, connection, method == ControlMethod::MouseDown, p, cx).await,
        ),
        ControlMethod::Scroll => flat(scroll(core, connection, p, cx).await),
        ControlMethod::HoldKey => flat(hold_key(core, connection, p, cx).await),
        ControlMethod::PlaceWindow => match place_window_action(core, p, cx).await {
            Ok(mut reply) => {
                add_app_note_placed(&mut reply, cx).await;
                Ok(reply)
            }
            Err(e) => Err(e),
        },
        ControlMethod::ElementAction => flat(element_action(core, connection, p, cx).await),
        _ => return None,
    })
}

async fn route_plain(
    core: &Entity<Core>,
    connection: u64,
    method: ControlMethod,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    match method {
        // App Notes (ADR 0037): Settings shows them, so a change redraws it.
        m if m.is_app_notes() => app_notes(core, m, p, cx),
        ControlMethod::UseDisplay => use_display(core, connection, p, cx).await,
        ControlMethod::CreateDisplay => create(core, connection, p, cx).await,
        ControlMethod::EndDisplay => end_display(core, connection, p, None, cx).await,
        ControlMethod::FinishDisplay => finish_display(core, connection, p, cx).await,
        ControlMethod::RecordStart => record_start(core, p, cx).await,
        ControlMethod::RecordStop => record_stop(core, p, cx).await,
        ControlMethod::Settle => settle_screenshot(core, p, cx).await,
        ControlMethod::Screenshot => screenshot(core, p, cx).await,
        ControlMethod::InputQueue => input_queue_action(core, connection, p, cx).await,
        ControlMethod::CursorPosition => cursor_position(core, p, cx).await,
        ControlMethod::ListWindows if wire::list_windows_strays(p) => {
            list_strays(core, p, cx).await
        }
        ControlMethod::ListWindows if let Some(own) = wire::own_window(p) => {
            own_window::find(core, connection, p, own, cx).await
        }
        ControlMethod::ListWindows => list_windows(core, p, cx).await,
        ControlMethod::SetDisposition => set_disposition(core, p, cx).await,
        ControlMethod::WindowState => window_state_action(core, p, cx).await,
        ControlMethod::WaitForChange => wait_for_change(core, connection, p, cx).await,
        ControlMethod::CancelWaitForChange | ControlMethod::CancelWaitForControl => {
            waits::cancel(connection, p)
        }
        ControlMethod::LaunchApp => launch_app(core, p, cx).await,
        other => route_help(core, connection, other, p, cx).await,
    }
}

async fn route_help(
    core: &Entity<Core>,
    connection: u64,
    method: ControlMethod,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    match method {
        ControlMethod::ReportContext => report_context(core, p, cx).await,
        ControlMethod::FileReport => file_report(p, cx).await,
        ControlMethod::ResetPermissions => reset_permissions(p, cx).await,
        ControlMethod::AgentReady => Ok(agent_ready(p, cx)),
        ControlMethod::RequestHelp => request_help(core, p, cx).await,
        ControlMethod::WithdrawHelp => withdraw_help(core, p, cx),
        ControlMethod::AnswerHelp => answer_help(core, p, cx),
        ControlMethod::RequestControl => request_control(core, p, cx),
        ControlMethod::WindowAccess => window_access(core, p, cx).await,
        ControlMethod::WithdrawControlRequest => withdraw_control_request(core, p, cx),
        ControlMethod::WaitForControl => wait_for_control(core, connection, p, cx).await,
        other => Err(ControlError::invalid(format!(
            "unknown method {}",
            other.as_ref()
        ))),
    }
}

fn app_notes(
    core: &Entity<Core>,
    method: ControlMethod,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let (reply, changed) =
        agent_screen_mcp::answer_app_notes(crate::state::store(), method, p.raw())
            .map_err(ControlError::invalid)?;
    if changed {
        core.update(cx, |_, cx| cx.notify());
    }
    Ok(reply)
}

async fn debug_or_unknown(
    core: &Entity<Core>,
    connection: u64,
    method: &str,
    p: &Params,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    match crate::control::debug::handle(core, connection, method, p, cx).await {
        Some(result) => result,
        None => Err(ControlError::invalid(format!("unknown method {method}"))),
    }
}
