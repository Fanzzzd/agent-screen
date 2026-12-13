//! Serves control requests from Agent Sessions. Coordinates are in points
//! relative to the display's top-left corner, the same space as screenshots.

mod access;
mod dispatch;
mod displays;
mod elements;
mod input;
mod launch;
mod queue;
mod screenshot;
mod takeover;
#[cfg(test)]
mod tests;
mod user_display;
mod windows;

use self::dispatch::handle_one;
use self::displays::lifetime::ended_error;
use self::input::forget_grab;
use self::input::popups::{
    TYPED_UNDER_HOLD, finish_menu_close, open_menus, popup_still_open, update_menus,
};
use self::user_display::is_user_display;
use self::windows::opened::forget_action;
use crate::control::off;
use crate::control::server::cast;
use crate::control::server::{ControlError, Reply};
use crate::core::Core;
use crate::model::DisplayId;
use gpui::{AsyncApp, Entity};
use serde_json::{Map, Value, json};
use std::time::Instant;

pub(super) use access::transfer::{transfer_window, transfer_window_with_seq};
pub(super) use displays::changes::{ChangeCountHold, hold_change_counting};
pub(super) use displays::lifetime::{display, ended_during_lifetime, ended_during_lifetime_in};
pub(super) use elements::own_windows;
pub(crate) use input::keyboard_borrow::sync_glow;
pub(super) use input::popups::AIMED_POPUP;
pub(crate) use input::release_hold;
pub(super) use input::{replay, target};
pub(super) use queue::front_drive::{Drive, Step};
pub(super) use queue::resolve_queue_intent;
pub(crate) use windows::place_lifecycle::place;
pub(crate) use windows::place_lifecycle::place_and_hold;
pub(crate) use windows::reopen::{
    begin_reopen_handover, forget_reopened, forget_reopened_for_pid, keep_reopened_with_user,
    note_reopen_pid_activated, note_reopen_user_input, reopened_can_return, reopened_token,
    reopened_user_took_for,
};
pub(crate) use windows::strays::catch_again;

type Params = Map<String, Value>;

struct CallGuard {
    dropped: std::sync::Arc<std::sync::Mutex<Vec<(String, u64)>>>,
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
        if !self.finished
            && !self.key.is_empty()
            && let Ok(mut g) = self.dropped.lock()
        {
            g.push((
                std::mem::take(&mut self.key),
                crate::num::millis(self.started_at.elapsed()),
            ));
        }
    }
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
    if let Some(done) = on_phone(&core, connection, method, &p, cx).await {
        return done;
    }
    // A click, drag, scroll, element action or launch focuses the agent's
    // window too: hand key focus back to the user's window in a shared app
    // once it's done, as after keys.
    let pointer = matches!(
        method,
        "click" | "drag" | "mouseUp" | "scroll" | "elementAction" | "launchApp"
    )
    .then(|| Args(&p).int("displayId"))
    .flatten()
    .map(cast::display_id);
    let timeline = recorded(method, &p);
    let shown = Args(&p).int("displayId").map(cast::display_id);
    let user_disp = shown.is_some_and(|id| is_user_display(&core, id, cx));
    let call_guard = (!method.starts_with("debug"))
        .then(|| begin_session_call(&core, connection, &p, shown, cx))
        .flatten();
    // Window Turn (ADR 0030) and structured negotiation (#412): the state,
    // purpose, promise, and expected duration the call carries.
    let turn = crate::control::turn::turn_arg(&p)?;
    let purpose = crate::control::turn::purpose_arg(&p)?;
    let promise = crate::control::turn::promise_arg(&p, turn)?;
    let _expect_secs = crate::control::turn::expect_seconds_arg(&p)?;
    let turn_window = Args(&p).int("windowId").map(cast::id32);
    let agent_call = !method.starts_with("debug") && !user_disp;
    let only_turn = method == "setDisposition" && !p.contains_key("disposition");
    // A call that names a window away on a visit fails at once.
    if agent_call
        && let (Some(id), Some(window)) = (shown, turn_window)
        && !matches!(method, "waitForChange" | "placeWindow")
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
        .and_then(|id| crate::control::turn::call_kind(method).map(|call| (id, call)));
    // Ends with the call however it ends, an early return or a cancel
    // included, so the window never stays busy.
    let call_turn = turn_call
        .map(|(id, call)| crate::control::turn::CallTurn::start(&core, id, turn_window, call, cx));
    if let Some(id) = shown {
        before_input(&core, id, method, user_disp, &mut p, cx).await?;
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
    let next = agent_screen_model::popup_hold::Next::of(
        method,
        p.get("keys").and_then(Value::as_str),
        p.get("text").and_then(Value::as_str),
    );
    // The menus open at the agent's last call, for this input.
    let seen = shown.map(open_menus).unwrap_or_default();
    let mut reply = handle_one(core.clone(), connection, method, p, cx).await;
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
            .filter(|_| method == "placeWindow")
    });
    note_turn_after(
        &core,
        TurnAfter {
            method,
            shown,
            agent_call,
            turn,
            purpose,
            promise,
            turn_window,
            turn_call: turn_call.is_some(),
        },
        &mut reply,
        cx,
    )
    .await;
    // The menus the agent's next input may be meant for.
    if !user_disp && let Some(id) = shown {
        update_menus(id, method, seen, held.is_some(), &mut reply, cx).await;
    }
    // The session's next input on the display is over: once it ran, the
    // grant its real click's pop-up held open ends, and the user's front
    // app comes back. Typing keeps it, and so do Return, Escape and Tab
    // while a pop-up of the app is still open after them. One that was
    // refused, or waits, sent nothing, and the hold goes on
    // (`Queue::next_input`). Run or cut short, it may have closed the
    // pop-up itself.
    if let Some(request) = held
        && agent_screen_model::popup_hold::is_next_input(method)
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

/// Notes a call in the session it names, and rebinds the connection to it.
fn begin_session_call(
    core: &Entity<Core>,
    connection: u64,
    p: &Params,
    shown: Option<DisplayId>,
    cx: &mut AsyncApp,
) -> Option<CallGuard> {
    let named_key = Args(p).string("sessionKey").filter(|s| !s.is_empty());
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

/// The session's next input on the display is over: once it ran, the
/// grant its real click's pop-up held open ends, and the user's front
/// app comes back. Typing keeps it, and so do Return, Escape and Tab
/// while a pop-up of the app is still open after them. One that was
/// refused, or waits, sent nothing, and the hold goes on
/// (`Queue::next_input`). Run or cut short, it may have closed the
/// pop-up itself.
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
            log::info!("input queue: the next input ran; the pop-up's hold ends");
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

/// What a call said about its window turn, and what it did, for
/// `note_turn_after`.
struct TurnAfter<'a> {
    method: &'a str,
    shown: Option<DisplayId>,
    agent_call: bool,
    turn: Option<agent_screen_model::window_turn::Turn>,
    purpose: Option<String>,
    promise: agent_screen_model::window_turn::Promise,
    turn_window: Option<u32>,
    turn_call: bool,
}

/// The turn, purpose and yield promise take effect as the call ends: for
/// the window it names, or every window on the display for computer's
/// calls. Then the turns the display's windows are in go into the reply.
async fn note_turn_after(
    core: &Entity<Core>,
    after: TurnAfter<'_>,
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
    } = after;
    // `inputQueue` carries `purpose` for its queue request, not Window Turns.
    if method != "inputQueue"
        && (turn.is_some() || purpose.is_some())
        && let Some(id) = shown
    {
        let every = turn_window.is_none()
            && (crate::control::turn::reply_scope(method, None).is_none()
                || method == "setDisposition");
        if turn_window.is_some() || every {
            crate::control::turn::apply_turn(core, id, turn_window, turn, purpose, promise, cx)
                .await;
        }
    }
    // A call that names a window without reading or acting on it, as
    // place_window or launch_app, counts as use of it (ADR 0030).
    if agent_call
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

/// What an input needs settled before it runs on the display it names: a
/// closing menu, the pop-up it is aimed at, the pop-up watches it ends.
async fn before_input(
    core: &Entity<Core>,
    id: DisplayId,
    method: &str,
    user_disp: bool,
    p: &mut Params,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    if !user_disp && matches!(method, "click" | "mouseDown" | "key" | "type") {
        // A menu the last input closed, as Return choosing its item, may
        // still be fading out, and a click then gets lost.
        finish_menu_close(core, id, method, cx).await?;
    }
    // The pop-up a click, a press or a drag's press is aimed at goes with
    // the call to whichever route takes it, and into the Input Queue with
    // one that waits there: each checks again, as it presses, that the
    // pop-up is what it hits (#348, `aimed_at`).
    if !user_disp
        && matches!(method, "click" | "mouseDown" | "drag")
        && let Some(aim) = popup_still_open(core, id, method, p, cx).await?
    {
        p.insert(AIMED_POPUP.into(), aim.to_json());
    }
    // A pop-up an earlier click opened may close by this input: the
    // watches of those clicks end here (ADR 0028).
    if agent_screen_model::popup_hold::is_next_input(method)
        || matches!(method, "mouseDown" | "move")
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
    p: &Params,
    cx: &mut AsyncApp,
) -> Option<Reply> {
    if method.starts_with("debug") || matches!(method, "createDisplay" | "useDisplay") {
        return None;
    }
    let id = cast::display_id(Args(p).int("displayId")?);
    let phone = crate::control::phone::phone_for(core, id, cx)?;
    Some(
        crate::control::phone::on_display(core, connection, method, id, &phone, &Args(p), cx)
            .await
            .and_then(reply),
    )
}

/// The timeline line an agent action adds to a recording of its display:
/// the action and its arguments, in screenshot pixels as the agent gave them.
fn recorded(method: &str, p: &Params) -> Option<(DisplayId, Value)> {
    let id = cast::display_id(Args(p).int("displayId")?);
    if !crate::mac::recording::is_recording(id) {
        return None;
    }
    let kept = matches!(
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
            | "placeWindow"
            | "requestHelp"
            | "withdrawHelp"
            | "requestControl"
            | "withdrawControlRequest"
            | "windowAccess"
    );
    if !kept {
        return None;
    }
    let mut event = Map::new();
    event.insert("action".into(), json!(method));
    for (key, value) in p {
        if key != "displayId" && key != "sessionKey" && !value.is_null() {
            event.insert(key.clone(), value.clone());
        }
    }
    Some((id, Value::Object(event)))
}

/// Methods that see or drive the display. The rest (ending a display,
/// asking for help, waiting for control) work without permissions.
fn needs_permissions(method: &str) -> bool {
    !matches!(
        method,
        "endDisplay"
            | "requestHelp"
            | "requestControl"
            | "withdrawControlRequest"
            | "waitForControl"
            | "setDisposition"
            | "windowAccess"
            | "listWindows"
            | "agentReady"
            | "reportContext"
            | "fileReport"
            | "inputQueue"
            | "cancelWaitForChange"
            // The way out of a permission macOS won't turn on.
            | "resetPermissions"
    ) && !method.starts_with("debug")
}

/// Fail with what the user has to do when a permission is missing, and put
/// the setup window in front of them once for each state.
async fn permitted(cx: &mut AsyncApp) -> Result<(), ControlError> {
    use std::sync::atomic::Ordering;
    // The permission check's last answer, at most 2 s old. When it says
    // something is missing, look again off the UI thread: the user may have
    // just granted it, and the look can cost a window list.
    let mut missing = crate::mac::permissions::last().missing();
    if !missing.is_empty() {
        missing = cx
            .background_executor()
            .spawn(async { crate::mac::permissions::status().missing() })
            .await;
    }
    let mut reopen = crate::mac::permissions::NEEDS_REOPEN.load(Ordering::Relaxed);
    // macOS can apply the grant a moment after the first probe failed: look
    // again before sending the agent to the user.
    if missing.is_empty() && reopen {
        let works = cx
            .background_executor()
            .spawn(async { crate::mac::screenshot::can_capture() })
            .await;
        if works {
            crate::mac::permissions::NEEDS_REOPEN.store(false, Ordering::Relaxed);
            crate::control::ui_bridge::capture_works(cx);
            reopen = false;
        }
    }
    if missing.is_empty() && !reopen {
        return Ok(());
    }
    crate::control::ui_bridge::setup_for_agent((missing.clone(), reopen), cx);
    if missing.is_empty() {
        return Err(ControlError::with_code(
            "permission",
            "The user turned on Screen Recording, and macOS applies it only once Agent Screen reopens. Agent Screen has put its Settings window on the user's screen: tell the user to press Reopen Agent Screen there, then retry.",
        ));
    }
    let names: Vec<&str> = missing.iter().map(|p| p.english()).collect();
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
    method: &str,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    let named = p.string("sessionKey").filter(|k| !k.is_empty());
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
            && (!own || !matches!(method, "endDisplay" | "waitForControl"))
        {
            return Err(ended_error(id, d.kind, reason, own));
        }
        if !own {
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

/// Loosely typed request parameters from JSON.
pub(super) struct Args<'a>(pub(super) &'a Params);

impl Args<'_> {
    pub(super) fn string(&self, key: &str) -> Option<String> {
        self.0.get(key)?.as_str().map(String::from)
    }
    pub(super) fn number(&self, key: &str) -> Option<f64> {
        self.0.get(key)?.as_f64()
    }
    pub(super) fn int(&self, key: &str) -> Option<i64> {
        let value = self.0.get(key)?;
        value.as_i64().or_else(|| {
            // Integers a double holds exactly, matching `crates/mcp/src/tools/args.rs`:
            // whole numbers like `3.0` work, while fractional values like `7.8` are
            // rejected instead of silently rounding onto another live target.
            const EXACT: f64 = 9_007_199_254_740_992.0; // 2^53
            value
                .as_f64()
                .filter(|f| f.fract() == 0.0 && f.abs() <= EXACT)
                .map(|f| {
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "a whole number within 2^53 fits an i64"
                    )]
                    let whole = f as i64;
                    whole
                })
        })
    }
    pub(super) fn bool(&self, key: &str) -> Option<bool> {
        self.0.get(key)?.as_bool()
    }
    pub(super) fn flag(&self, key: &str) -> bool {
        self.bool(key) == Some(true)
    }
    pub(super) fn require(&self, key: &str) -> Result<f64, ControlError> {
        self.number(key)
            .ok_or_else(|| ControlError::invalid(format!("{key} is required")))
    }
    /// A string the method cannot run without: missing, empty or not a
    /// string is an error, never an empty default.
    pub(super) fn require_str(&self, key: &str) -> Result<&str, ControlError> {
        self.0
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ControlError::invalid(format!("{key} must be a non-empty string")))
    }
    /// An integer the method cannot run without: missing or not a number
    /// is an error, never `0`.
    pub(super) fn require_int(&self, key: &str) -> Result<i64, ControlError> {
        self.int(key)
            .ok_or_else(|| ControlError::invalid(format!("{key} must be an integer")))
    }
}
