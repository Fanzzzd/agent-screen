//! Serves control requests from Agent Sessions. Coordinates are in points
//! relative to the display's top-left corner, the same space as screenshots.

mod access;
mod dispatch;
mod displays;
mod elements;
mod input;
mod int_gate;
mod launch;
mod queue;
mod screenshot;
mod takeover;
#[cfg(test)]
mod tests;
mod user_display;
mod windows;
pub(super) mod wire;

use self::dispatch::handle_one;
use self::displays::lifetime::ended_error;
use self::input::forget_grab;
use self::input::popups::{
    TYPED_UNDER_HOLD, finish_menu_close, open_menus, popup_still_open, record_input_popup,
    update_menus,
};
use self::user_display::is_user_display;
use self::windows::opened::forget_action;
use crate::control::off;
use crate::control::server::cast;
use crate::control::server::{ControlError, Reply};
use crate::core::Core;
use crate::model::DisplayId;
use agent_screen_mcp::protocol::ControlMethod;
use gpui::{AsyncApp, Entity};
use serde_json::{Map, Value, json};
use std::time::Instant;

pub(super) use access::transfer::{transfer_window, transfer_window_with_seq};
pub(super) use access::withdrawn_error;
pub(super) use displays::changes::{ChangeCountHold, hold_change_counting};
pub(super) use displays::lifetime::{display, ended_during_lifetime, ended_during_lifetime_in};
pub(super) use input::popups::AIMED_POPUP;
pub(crate) use input::release_hold;
pub(super) use input::{RunStop, replay, target};
pub(super) use int_gate::whole as whole_int;
pub(super) use queue::front_drive::{Drive, Pass, Step};
pub(super) use queue::{Waiter, resolve_queue_intent};
pub(crate) use windows::place_lifecycle::{guard_after_real_input, place_and_hold};
pub(crate) use windows::reopen::{
    begin_reopen_handover, forget_reopened, forget_reopened_for_pid, keep_reopened_with_user,
    note_reopen_pid_activated, note_reopen_user_input, reopened_can_return, reopened_token,
    reopened_user_took_for,
};
pub(crate) use windows::strays::catch_again;
pub(super) use wire::{Args, own_windows};

pub(super) type Params = Map<String, Value>;

struct CallGuard {
    dropped: std::sync::Arc<parking_lot::Mutex<Vec<(String, u64)>>>,
    started_at: Instant,
    key: String,
    finished: bool,
}

impl CallGuard {
    fn finish(mut self, core: &Entity<Core>, cx: &mut AsyncApp) {
        self.finished = true;
        let key = std::mem::take(&mut self.key);
        core.update(cx, |c, _| {
            c.drain_dropped_calls();
            let now_ms = c.elapsed_ms();
            c.displays.sessions.note_call_end(&key, now_ms);
        });
    }
}

impl Drop for CallGuard {
    fn drop(&mut self) {
        if !self.finished && !self.key.is_empty() {
            self.dropped.lock().push((
                std::mem::take(&mut self.key),
                crate::num::millis(self.started_at.elapsed()),
            ));
        }
    }
}

struct CallMeta {
    pointer: Option<DisplayId>,
    shown: Option<DisplayId>,
    turn: Option<agent_screen_model::window_turn::Turn>,
    purpose: Option<String>,
    promise: agent_screen_model::window_turn::Promise,
    turn_window: Option<u32>,
    only_turn: bool,
}

fn parse_call_meta(parsed: Option<ControlMethod>, p: &Params) -> Result<CallMeta, ControlError> {
    let args = Args::new(p);
    let shown = wire::opt_display_id(&args);
    let pointer = parsed
        .is_some_and(ControlMethod::focuses_target_window)
        .then_some(shown)
        .flatten();
    // Window Turn (ADR 0030) and structured negotiation (#412): the state,
    // purpose, promise, and expected duration the call carries.
    let turn = wire::turn_arg(&args)?;
    let purpose = wire::purpose_arg(&args)?;
    let promise = wire::promise_arg(&args, turn)?;
    let _expect_secs = wire::expect_seconds_arg(&args)?;
    let turn_window = wire::window_id_arg(&args).map(cast::id32);
    let only_turn = parsed == Some(ControlMethod::SetDisposition) && !wire::has_disposition(&args);
    Ok(CallMeta {
        pointer,
        shown,
        turn,
        purpose,
        promise,
        turn_window,
        only_turn,
    })
}

pub(crate) async fn handle(
    core: Entity<Core>,
    connection: u64,
    method: &str,
    mut p: Params,
    cx: &mut AsyncApp,
) -> Reply {
    // Agent Screen's own, never a caller's to set.
    p.remove(AIMED_POPUP);
    // A malformed integer fails here, before any method reads it as absent.
    if let Some(error) = int_gate::malformed_int(&p) {
        return Err(error);
    }
    let parsed = ControlMethod::parse(method);
    if let Some(done) = on_phone(&core, connection, method, parsed, &p, cx).await {
        return done;
    }
    // A click, drag, scroll, element action or launch focuses the agent's
    // window too: hand key focus back to the user's window in a shared app
    // once it's done, as after keys.
    let CallMeta {
        pointer,
        shown,
        turn,
        purpose,
        promise,
        turn_window,
        only_turn,
    } = parse_call_meta(parsed, &p)?;
    let timeline = recorded(parsed, &p);
    let user_disp = shown.is_some_and(|id| is_user_display(&core, id, cx));
    let call_guard = (!method.starts_with("debug"))
        .then(|| begin_session_call(&core, connection, &p, shown, cx))
        .flatten();
    let agent_call = !method.starts_with("debug") && !user_disp;
    // A call that names a window away on a visit fails at once.
    if agent_call
        && let (Some(id), Some(window)) = (shown, turn_window)
        && !matches!(
            parsed,
            Some(ControlMethod::WaitForChange | ControlMethod::PlaceWindow)
        )
        && !only_turn
        && let Some(error) = crate::control::turn::away_error(&core, id, window, cx)
    {
        if let Some(guard) = call_guard {
            guard.finish(&core, cx);
        }
        return Err(error);
    }
    let turn_call = shown
        .filter(|_| agent_call)
        .and_then(|id| crate::control::turn::call_kind(parsed).map(|call| (id, call)));
    // Ends with the call however it ends, an early return or a cancel
    // included, so the window never stays busy.
    let call_turn = turn_call
        .map(|(id, call)| crate::control::turn::CallTurn::start(&core, id, turn_window, call, cx));
    let input_generation = shown
        .filter(|_| !user_disp && parsed.is_some_and(ControlMethod::clears_shown_popups_on_ok))
        .and_then(|id| input::live_generation(&core, id, cx));
    if let Some(id) = shown {
        before_input(&core, id, parsed, user_disp, &mut p, cx).await?;
    }
    // The pop-up that holds the session's grant open on this display, for
    // this input to end (ADR 0028).
    let held = shown.and_then(|id| {
        core.read_with(cx, |c, _| {
            c.input_queue
                .queue
                .popup_hold()
                .filter(|hold| hold.owner.display == id)
                .map(|hold| hold.request)
        })
    });
    // What this input does to a held pop-up: typing keeps the hold
    // (`popup_hold::Next`).
    let display_op = parsed.and_then(ControlMethod::display_op);
    let next = wire::popup_hold_next(display_op, &Args::new(&p));
    // The menus open at the agent's last call, for this input.
    let seen = shown.map(open_menus).unwrap_or_default();
    let mut reply = handle_one(core.clone(), connection, method, p, cx).await;
    // Turn and menu checks can finish out of order. Record the input's
    // pop-up before either yields to another call on this display.
    if let (Some(id), Some(generation), Ok(object)) = (shown, input_generation, &reply) {
        core.update(cx, |c, _| {
            record_input_popup(&mut c.displays, id, generation, object);
        });
    }
    if let Some(call_turn) = call_turn {
        call_turn.end(&core, cx);
    }
    if let Some(guard) = call_guard {
        guard.finish(&core, cx);
    }
    // The window place_window placed, when the agent named it by app:
    // `windowId`, or the placed window's own.
    let turn_window = turn_window.or_else(|| {
        let r = reply.as_ref().ok()?;
        r.get("windowId")
            .or_else(|| r.get("window")?.get("windowId"))
            .and_then(Value::as_u64)
            .and_then(|w| u32::try_from(w).ok())
            .filter(|_| parsed == Some(ControlMethod::PlaceWindow))
    });
    note_turn_after(
        &core,
        TurnAfter {
            method: parsed,
            shown,
            agent_call,
            turn,
            purpose,
            promise,
            turn_window,
            turn_call: turn_call.is_some(),
            only_turn,
        },
        &mut reply,
        cx,
    )
    .await;
    // The menus the agent's next input may be meant for.
    if !user_disp && let Some(id) = shown {
        update_menus(id, parsed, seen, held.is_some(), &mut reply, cx).await;
    }
    // The session's next input on the display is over: once it ran, the
    // grant its real click's pop-up held open ends, and the user's front
    // app comes back. Typing keeps it, and so do Return, Escape and Tab
    // while a pop-up of the app is still open after them. One that was
    // refused, or waits, sent nothing, and the hold goes on
    // (`Queue::next_input`). Run or cut short, it may have closed the
    // pop-up itself.
    if let Some(request) = held
        && display_op.is_some_and(agent_screen_model::popup_hold::is_next_input)
    {
        end_popup_hold(&core, request, next, &mut reply, cx).await;
    }
    if let Some((id, event)) = timeline
        && reply.is_ok()
    {
        crate::mac::recording::note(id, event);
    }
    if !user_disp
        && let Some(id) = pointer
        && let Some(forwarder) = core.read_with(cx, |c, _| c.existing_forwarder(id))
    {
        forwarder.keys_done().await;
    }
    reply
}

fn begin_session_call(
    core: &Entity<Core>,
    connection: u64,
    p: &Params,
    shown: Option<DisplayId>,
    cx: &mut AsyncApp,
) -> Option<CallGuard> {
    let named_key = wire::session_key_arg(&Args::new(p));
    core.update(cx, |c, cx| {
        c.drain_dropped_calls();
        let now_ms = c.elapsed_ms();
        let (key, rebound) = c.begin_session_call(connection, named_key.as_deref(), shown, now_ms);
        if rebound {
            cx.notify();
        }
        let key = key?;
        Some(CallGuard {
            dropped: c.dropped_calls.clone(),
            started_at: c.started_at_instant(),
            key,
            finished: false,
        })
    })
}

async fn end_popup_hold(
    core: &Entity<Core>,
    request: u64,
    next: agent_screen_model::popup_hold::Next,
    reply: &mut Reply,
    cx: &mut AsyncApp,
) {
    use agent_screen_model::popup_hold::Next;
    let sent = reply.is_ok();
    let window = core.read_with(cx, |c, _| {
        c.input_queue
            .queue
            .popup_hold()
            .filter(|hold| hold.request == request)
            .map(|hold| hold.window)
    });
    let open_after = match window {
        Some(window) if sent && next == Next::MovesOn => {
            off(cx, move || {
                crate::mac::popups::held_open(request, window).is_some()
            })
            .await
        }
        _ => false,
    };
    let ended = core.update(cx, |c, cx| {
        let ended = c.input_queue.next_input(request, next, sent, open_after);
        if ended {
            tracing::info!("input queue: the next input ran; the pop-up's hold ends");
            cx.notify();
        }
        ended
    });
    if !ended
        && sent
        && next != Next::Other
        && let Ok(object) = reply
    {
        let note = match object.get("note").and_then(Value::as_str) {
            Some(note) => format!("{note} {TYPED_UNDER_HOLD}"),
            None => TYPED_UNDER_HOLD.to_string(),
        };
        object.insert("note".into(), json!(note));
    }
}

struct TurnAfter {
    method: Option<ControlMethod>,
    shown: Option<DisplayId>,
    agent_call: bool,
    turn: Option<agent_screen_model::window_turn::Turn>,
    purpose: Option<String>,
    promise: agent_screen_model::window_turn::Promise,
    turn_window: Option<u32>,
    turn_call: bool,
    /// A `set_disposition` that only says a turn or purpose.
    only_turn: bool,
}

/// The display has no say in the window the call named, so its turn
/// changed nothing (#542). A `set_disposition` that only said the turn
/// answers that. Any other call did its own work, a disposition written
/// included, and keeps its answer: an object reply carries the refusal as
/// its `turnRefused`.
fn turn_refused(reply: &mut Reply, error: ControlError, only_turn: bool) {
    match reply {
        Ok(_) if only_turn => *reply = Err(error),
        Ok(object) => {
            object.insert("turnRefused".into(), json!(error.message));
        }
        Err(_) => {}
    }
}

async fn note_turn_after(
    core: &Entity<Core>,
    after: TurnAfter,
    reply: &mut Reply,
    cx: &mut AsyncApp,
) {
    let TurnAfter {
        method,
        shown,
        agent_call,
        turn,
        purpose,
        promise,
        turn_window,
        turn_call,
        only_turn,
    } = after;
    // `inputQueue` carries `purpose` for its queue request, not Window Turns.
    let mut refused = false;
    if method != Some(ControlMethod::InputQueue)
        && (turn.is_some() || purpose.is_some())
        && let Some(id) = shown
    {
        let every = turn_window.is_none()
            && (crate::control::turn::reply_scope(method, None).is_none()
                || method == Some(ControlMethod::SetDisposition));
        if (turn_window.is_some() || every)
            && let Err(error) =
                crate::control::turn::apply_turn(core, id, turn_window, turn, purpose, promise, cx)
                    .await
        {
            refused = true;
            turn_refused(reply, error, only_turn);
        }
    }
    // A call that names a window without reading or acting on it, as
    // place_window or launch_app, counts as use of it (ADR 0030).
    if agent_call
        && !refused
        && !turn_call
        && let Some(id) = shown
        && let Some(w) = turn_window.or_else(|| {
            reply
                .as_ref()
                .ok()
                .and_then(|r| r.get("window")?.get("windowId")?.as_u64())
                .and_then(|w| u32::try_from(w).ok())
        })
    {
        core.update(cx, |c, _| {
            let now = c.elapsed_ms();
            c.displays.turns.touch(id, w, now);
        });
    }
    if agent_call && let Some(id) = shown {
        crate::control::turn::attach(
            core,
            id,
            crate::control::turn::reply_scope(method, turn_window),
            reply,
            cx,
        );
    }
}

async fn before_input(
    core: &Entity<Core>,
    id: DisplayId,
    parsed: Option<ControlMethod>,
    user_disp: bool,
    p: &mut Params,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    if !user_disp
        && let Some(m) = parsed
        && m.waits_for_menu_close()
    {
        // A menu the last input closed, as Return choosing its item, may
        // still be fading out, and a click then gets lost.
        finish_menu_close(core, id, m, cx).await?;
    }
    // The pop-up a click, a press or a drag's press is aimed at goes with
    // the call to whichever route takes it, and into the Input Queue with
    // one that waits there: each checks again, as it presses, that the
    // pop-up is what it hits (#348, `aimed_at`).
    if !user_disp
        && let Some(m) = parsed
        && m.checks_aimed_popup()
        && let Some(aim) = popup_still_open(core, id, m, &Args::new(p), cx).await?
    {
        p.insert(AIMED_POPUP.into(), aim.to_json());
    }
    // A pop-up an earlier click opened may close by this input: the
    // watches of those clicks end here (ADR 0028).
    if parsed
        .and_then(ControlMethod::display_op)
        .is_some_and(agent_screen_model::popup_hold::is_next_input)
        || matches!(parsed, Some(ControlMethod::MouseDown | ControlMethod::Move))
    {
        crate::mac::popups::acted(id);
    }
    Ok(())
}

/// A phone's handle goes to the phone (ADR 0033): none of what follows for
/// Mac windows, menus and pop-ups applies to it.
async fn on_phone(
    core: &Entity<Core>,
    connection: u64,
    method: &str,
    parsed: Option<ControlMethod>,
    p: &Params,
    cx: &mut AsyncApp,
) -> Option<Reply> {
    if method.starts_with("debug") || parsed.is_some_and(ControlMethod::is_display_creation) {
        return None;
    }
    let args = Args::new(p);
    let id = wire::opt_display_id(&args)?;
    let phone = crate::control::phone::phone_for(core, id, cx)?;
    Some(
        crate::control::phone::on_display(
            core,
            connection,
            (method, parsed),
            id,
            &phone,
            &args,
            cx,
        )
        .await
        .and_then(reply),
    )
}

fn recorded(method: Option<ControlMethod>, p: &Params) -> Option<(DisplayId, Value)> {
    let m = method.filter(|m| m.is_recorded_action())?;
    let id = wire::opt_display_id(&Args::new(p))?;
    if !crate::mac::recording::is_recording(id) {
        return None;
    }
    Some((id, crate::mac::recording::sanitize_action(m.as_ref(), p)))
}

/// Methods that see or drive the display. The rest (ending a display,
/// asking for help, waiting for control) work without permissions.
fn needs_permissions(method: &str, parsed: Option<ControlMethod>) -> bool {
    !method.starts_with("debug") && parsed.is_none_or(ControlMethod::needs_permissions)
}

/// Fail with what the user has to do when a permission is missing, and put
/// the setup window in front of them once for each state.
async fn permitted(cx: &mut AsyncApp) -> Result<(), ControlError> {
    use crate::mac::permissions;

    let mut status = permissions::last();
    if !status.ready() {
        status = cx
            .background_executor()
            .spawn(async { permissions::status() })
            .await;
    }
    if status.ready() {
        return Ok(());
    }
    crate::control::ui_bridge::setup_for_agent(status, cx);
    if status.complete() {
        return Err(ControlError::with_code(
            "permission",
            "The user turned on Screen Recording, and macOS applies it only once Agent Screen reopens. Agent Screen has put its Settings window on the user's screen: tell the user to press Reopen Agent Screen there, then retry.",
        ));
    }
    let names: Vec<&str> = status.missing().iter().map(|p| p.english()).collect();
    Err(ControlError::with_code(
        "permission",
        format!(
            "Agent Screen is missing the macOS {} permission, and only the user can grant it. \
             Agent Screen has put its Settings window on the user's screen (also reachable from its \
             menu bar icon). Tell the user to press Turn On… beside it in that window, which opens \
             System Settings with a helper to add or switch on Agent Screen. Retry after that; until \
             then every call fails the same way.",
            names.join(" and ")
        ),
    ))
}

/// A display the request's Agent Session may use for `method`: one it
/// owns, and still live unless the method is about ending. The request
/// names its session with `sessionKey`, so one connection serves several
/// sessions (ADR 0016). An MCP server built before that names none; then
/// it is the last session that called createDisplay on the connection.
pub(super) fn usable(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    id: DisplayId,
    method: Option<ControlMethod>,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    let named = wire::session_key_arg(p);
    core.read_with(cx, |c, _| {
        let Some(d) = c.displays.get(id) else {
            // Gone or never there: the method's own lookup says which.
            return Ok(());
        };
        let mine = named.as_ref().or_else(|| c.sessions.get(&connection));
        let owner = d.owner.as_ref().map(|o| &o.session_key);
        let own = mine.is_some() && owner == mine;
        // An ended display says why to anyone, so an agent whose client
        // restarted its MCP server learns its earlier session ended (#326).
        if let Some(reason) = d.ended
            && (!own || !method.is_some_and(ControlMethod::allowed_on_ended_display))
        {
            return Err(ended_error(id, d.kind, reason, own));
        }
        if !own {
            if method == Some(ControlMethod::EndDisplay)
                && c.displays.transit.display == Some(id)
                && d.owner.is_none()
                && c.end_transactions
                    .idempotent_for_display(id, mine.map(String::as_str), true)
                    .is_some()
            {
                return Ok(());
            }
            return Err(ControlError::not_found(if d.is_user_display() {
                format!(
                    "screen {id} is attached to another session; call use_display once it is free"
                )
            } else if d.is_unheld() {
                // A display the user made: its windows are the user's, and
                // place_window takes or asks for them (ADR 0017).
                format!(
                    "display {id} ({}) is a display no agent session uses, such as one the user made; you can't act on it. To use a window on it, call place_window on your own display with the app's name: Agent Screen moves the window to your display or asks the user for it on a card, as the user's Autonomy Mode allows",
                    d.label()
                )
            } else {
                format!("display {id} belongs to another session; call create_display to get yours")
            }));
        }
        Ok(())
    })
}

/// A method's result as a reply; `return reply(...)` leaves a method early.
fn reply(value: Value) -> Reply {
    match value {
        Value::Object(map) => Ok(map),
        Value::Null => Ok(Map::new()),
        other => Err(ControlError::failed(format!(
            "a method answered {other}, which is not an object"
        ))),
    }
}

/// Display `id` ended, or closed: its latest action goes with it, which
/// stops that action's readings and looks, and so does a title bar the
/// agent held there. A display that closed empty stays connected as a
/// Spare, and the next session's display of its size has its id: it takes
/// over neither, so it adopts no window the earlier session's action
/// opened and drags none of its windows.
pub(crate) fn forget_display(id: DisplayId) {
    forget_action(id);
    forget_grab(id);
}

#[cfg(test)]
mod recorded_tests {
    use super::*;

    #[test]
    fn every_recorded_control_method_redacts_secret_sentinels() {
        let s = "SECRET_SENTINEL_918273";
        let payload = json!({
            "displayId": 1, "sessionKey": s, "text": s, "keys": s, "key": s,
            "value": s, "reason": s, "steps": [s], "resume": s, "words": s,
            "userInstruction": s, "purpose": s, "open": s, "url": s,
            "args": [s], "arguments": [s], "environment": {"K": s}, "path": s,
            "inputSource": s, "apps": [s]
        })
        .as_object()
        .cloned()
        .unwrap_or_default();
        let recorded_methods = [
            ControlMethod::Click,
            ControlMethod::MouseDown,
            ControlMethod::MouseUp,
            ControlMethod::Move,
            ControlMethod::Drag,
            ControlMethod::Scroll,
            ControlMethod::Type,
            ControlMethod::Key,
            ControlMethod::HoldKey,
            ControlMethod::ElementAction,
            ControlMethod::LaunchApp,
            ControlMethod::PlaceWindow,
            ControlMethod::RequestHelp,
            ControlMethod::WithdrawHelp,
            ControlMethod::RequestControl,
            ControlMethod::WithdrawControlRequest,
            ControlMethod::WindowAccess,
        ];
        for method in recorded_methods {
            assert!(method.is_recorded_action(), "{method:?}");
            let event = crate::mac::recording::sanitize_action(method.as_ref(), &payload);
            let serialized = event.to_string();
            assert!(!serialized.contains(s), "{method:?}: {serialized}");
            assert_eq!(event["action"], json!(method.as_ref()));
        }
    }
}
