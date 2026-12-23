//! Admits each control request and routes it to its domain handler.

use super::access::window_access;
use super::displays::changes::watch_for_changes;
use super::displays::lifetime::ended_error;
use super::displays::{create, end_display};
use super::elements::watch::{cancel_wait_for_change, wait_for_change};
use super::elements::{add_app_note_placed, element_action, window_state_action};
use super::input::hold_key::hold_key;
use super::input::keyboard::{key_action, type_action};
use super::input::mouse::{click_action, drag_action, mouse_button_action};
use super::input::{cursor_position, finish_arm, move_pointer, scroll};
use super::launch::launch_app;
use super::queue::input_queue_action;
use super::screenshot::{record_start, record_stop, screenshot, settle_screenshot};
use super::takeover::{
    agent_ready, answer_help, cancel_wait_for_control, file_report, report_context,
    request_control, request_help, reset_permissions, wait_for_control, withdraw_control_request,
    withdraw_help,
};
use super::user_display::{DisplayBinding, is_user_display, use_display, user_displays_off};
use super::windows::place::place_window_action;
use super::windows::{list_strays, list_windows, set_disposition};
use super::{Args, CallMeta, Params, needs_permissions, permitted, reply, usable, wire};
use crate::control::server::{ControlError, Reply};
use crate::core::Core;
use crate::mac::cg;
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
    let refresh_acted = || {
        if let Some(id) = acting {
            crate::mac::catch::agent_acted(id);
        }
    };
    if let Some(m) = parsed
        && let Some(reply) = route_acting(core, connection, m, &args, refresh_acted, cx).await
    {
        return reply;
    }
    let result = match parsed {
        Some(m) => route_plain(core, connection, m, &args, cx).await,
        None => debug_or_unknown(core, connection, method, p, cx).await,
    };
    refresh_acted();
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
        if let Some(op) = parsed.and_then(ControlMethod::display_op)
            && let Some(kind) = core.read_with(cx, |c, _| c.displays.get(id).map(|d| d.kind))
            && let Err(reason) = agent_screen_model::display_policy::admit(kind, op)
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
        if !now.is_some_and(|d| {
            d.kind == binding.kind
                && d.lifetime == binding.lifetime
                && d.ended == binding.ended
                && d.owner.as_ref().map(|o| &o.session_key) == binding.session.as_ref()
        }) {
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
            crate::control::front_queue::operation(m, p)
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
    }
    ControlFlow::Continue(Some(id))
}

async fn route_acting(
    core: &Entity<Core>,
    connection: u64,
    method: ControlMethod,
    p: &Args<'_>,
    refresh_acted: impl Fn(),
    cx: &mut AsyncApp,
) -> Option<Reply> {
    if let Some(front_method) = method.front_method() {
        let first = match front_method {
            FrontMethod::Click => click_action(core, connection, p, None, None, cx).await,
            FrontMethod::Type => type_action(core, connection, p, None, cx).await,
            FrontMethod::Key => key_action(core, connection, p, None, cx).await,
        };
        let first = finish_arm(first, refresh_acted);
        return Some(
            crate::control::front_queue::queue_if_blocked(
                core,
                connection,
                front_method,
                p,
                first,
                None,
                cx,
            )
            .await,
        );
    }
    Some(match method {
        ControlMethod::Move => {
            finish_arm(move_pointer(core, connection, p, cx).await, refresh_acted)
        }
        ControlMethod::Drag => {
            finish_arm(drag_action(core, connection, p, cx).await, refresh_acted)
        }
        ControlMethod::MouseDown | ControlMethod::MouseUp => finish_arm(
            mouse_button_action(core, connection, method == ControlMethod::MouseDown, p, cx).await,
            refresh_acted,
        ),
        ControlMethod::Scroll => finish_arm(scroll(core, connection, p, cx).await, refresh_acted),
        ControlMethod::HoldKey => {
            finish_arm(hold_key(core, connection, p, cx).await, refresh_acted)
        }
        ControlMethod::PlaceWindow => match place_window_action(core, p, cx).await {
            Ok(mut reply) => {
                add_app_note_placed(&mut reply, cx).await;
                Ok(reply)
            }
            Err(e) => Err(e),
        },
        ControlMethod::ElementAction => {
            finish_arm(element_action(core, connection, p, cx).await, refresh_acted)
        }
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
        ControlMethod::EndDisplay => end_display(core, connection, p, cx).await,
        ControlMethod::RecordStart => record_start(core, p, cx).await,
        ControlMethod::RecordStop => record_stop(core, p, cx).await,
        ControlMethod::Settle => settle_screenshot(core, p, cx).await,
        ControlMethod::Screenshot => screenshot(core, p, cx).await,
        ControlMethod::InputQueue => input_queue_action(core, connection, p, cx).await,
        ControlMethod::CursorPosition => cursor_position(core, p, cx).await,
        ControlMethod::ListWindows if wire::list_windows_strays(p) => {
            list_strays(core, p, cx).await
        }
        ControlMethod::ListWindows => list_windows(core, p, cx).await,
        ControlMethod::SetDisposition => set_disposition(core, p, cx).await,
        ControlMethod::WindowState => window_state_action(core, p, cx).await,
        ControlMethod::WaitForChange => wait_for_change(core, connection, p, cx).await,
        ControlMethod::CancelWaitForChange => cancel_wait_for_change(connection, p),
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
        ControlMethod::CancelWaitForControl => cancel_wait_for_control(connection, p),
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
    let (reply, changed) = crate::control::app_notes::handle(method, p)?;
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
