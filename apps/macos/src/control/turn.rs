//! Window Turn on the platform (ADR 0030): what each call does to the
//! windows it names, the `turn` a call carries, the `turns` entries a
//! reply carries, and the moves `window_turn` decides.
//!
//! The model decides; this side counts calls, moves windows one at a time
//! with `agent::transfer_window`, and answers place_window for a window
//! another live session has.

use super::off;
use super::server::ControlError;
use crate::core::Core;
use crate::mac::windows;
use crate::model::{DisplayId, WindowTarget};
use agent_screen_model::held::Held;
use agent_screen_model::window_turn::{self, Call, Intent, Next, Promise, Turn, Why};
use gpui::{AsyncApp, Entity};
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How often the mover looks for a window due to move.
const TICK: Duration = Duration::from_millis(250);

/// A call dropped before [`CallTurn::end`]: its display, window, kind and
/// when.
type Dropped = (DisplayId, Option<u32>, Call, Instant);

enum Failed {
    Error(String),
    Protected(String),
}

thread_local! {
    /// The mover runs.
    static MOVING: Cell<bool> = const { Cell::new(false) };
    /// A move to a waiter that failed, by `(window, waiter, display_lifetime, wait_token)`:
    /// only the exact matching `place_window` call consumes or clears it.
    static FAILED: RefCell<HashMap<(u32, DisplayId, u64, u64), Failed>> =
        RefCell::new(HashMap::new());
    /// Active display request sequence owned by a queued `take_turn` waiter so
    /// the mover enforces supersession inside `transfer_window` and the move
    /// lane (#414).
    static WAIT_SEQ: RefCell<HashMap<(u32, DisplayId, u64, u64), u64>> =
        RefCell::new(HashMap::new());
    /// Calls that ended without [`CallTurn::end`]: an early return or a
    /// cancelled call, with when. [`settle`] counts them as ended then.
    static ENDED: RefCell<Vec<Dropped>> = const { RefCell::new(Vec::new()) };
}

/// What `method` does to the window or display it names.
pub(super) fn call_kind(method: &str) -> Option<Call> {
    match method {
        "click" | "mouseDown" | "mouseUp" | "move" | "drag" | "scroll" | "key" | "holdKey"
        | "type" | "elementAction" => Some(Call::Input),
        "screenshot" | "windowState" => Some(Call::Read),
        "waitForChange" => Some(Call::Wait),
        _ => None,
    }
}

/// The calls whose reply covers every window of the display: the rest name
/// one window, or none.
fn display_wide(method: &str) -> bool {
    matches!(
        method,
        "click"
            | "mouseDown"
            | "mouseUp"
            | "move"
            | "drag"
            | "scroll"
            | "key"
            | "holdKey"
            | "type"
            | "screenshot"
            | "settle"
            | "listWindows"
            | "zoom"
    )
}

/// What a call's reply covers: every window (None), one, or only news
/// (`Some(0)`, a window id nothing has).
pub(super) fn reply_scope(method: &str, window: Option<u32>) -> Option<u32> {
    match window {
        Some(w) => Some(w),
        None if display_wide(method) => None,
        None => Some(0),
    }
}

/// The `turn` a call carries, checked before it runs.
pub(super) fn turn_arg(p: &Map<String, Value>) -> Result<Option<Turn>, ControlError> {
    match p.get("turn").and_then(Value::as_str) {
        None => Ok(None),
        Some(text) => Turn::parse(text)
            .map(Some)
            .ok_or_else(|| ControlError::invalid("turn must be use, free or done")),
    }
}

pub(super) fn purpose_arg(p: &Map<String, Value>) -> Result<Option<String>, ControlError> {
    let Some(raw) = p.get("purpose") else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let text = raw
        .as_str()
        .ok_or_else(|| ControlError::invalid("purpose must be a string"))?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > window_turn::PURPOSE_MAX {
        return Err(ControlError::invalid(format!(
            "purpose must be at most {} characters",
            window_turn::PURPOSE_MAX
        )));
    }
    Ok(Some(trimmed.to_string()))
}

pub(super) fn expect_seconds_arg(p: &Map<String, Value>) -> Result<Option<u64>, ControlError> {
    let Some(raw) = p.get("expectSeconds") else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let secs = raw
        .as_u64()
        .ok_or_else(|| ControlError::invalid("expectSeconds must be a positive integer"))?;
    window_turn::clean_expect_secs(secs)
        .map(Some)
        .ok_or_else(|| {
            ControlError::invalid(format!(
                "expectSeconds must be between 1 and {}",
                window_turn::MAX_NEGOTIATION_SECS
            ))
        })
}

pub(super) fn promise_arg(
    p: &Map<String, Value>,
    turn: Option<Turn>,
) -> Result<Promise, ControlError> {
    let in_seconds = match p.get("inSeconds") {
        None | Some(Value::Null) => None,
        Some(raw) => {
            let secs = raw
                .as_u64()
                .ok_or_else(|| ControlError::invalid("inSeconds must be a positive integer"))?;
            let clean = window_turn::clean_expect_secs(secs).ok_or_else(|| {
                ControlError::invalid(format!(
                    "inSeconds must be between 1 and {}",
                    window_turn::MAX_NEGOTIATION_SECS
                ))
            })?;
            Some(clean)
        }
    };
    let at_step_end = match p.get("atStepEnd") {
        None | Some(Value::Null) => false,
        Some(raw) => raw
            .as_bool()
            .ok_or_else(|| ControlError::invalid("atStepEnd must be a boolean"))?,
    };
    if (in_seconds.is_some() || at_step_end) && turn != Some(Turn::Free) {
        return Err(ControlError::invalid(
            "inSeconds and atStepEnd require turn free",
        ));
    }
    Ok(Promise {
        in_seconds,
        at_step_end,
    })
}

/// The call on display `id` names window `window`, which is away from it
/// on a visit: it fails at once with the entry (place_window and
/// wait_for_change excepted, which the caller leaves out).
pub(super) fn away_error(
    core: &Entity<Core>,
    id: DisplayId,
    window: u32,
    cx: &mut AsyncApp,
) -> Option<ControlError> {
    core.update(cx, |c, _| {
        settle(c);
        let slot = c.displays.turns.slot(window)?;
        let away = slot.holder != id && slot.away.as_ref().is_some_and(|a| a.from == id);
        if !away {
            return None;
        }
        let now = c.elapsed_ms();
        let entries = c.displays.turn_entries(id, Some(window), now);
        Some(ControlError::with_code(
            "away",
            format!(
                "window {window} is with another agent session for now and comes back to you by itself. Work on something else, or call wait_for_change on it to wait until it is back\n{}",
                window_turn::line(&entries)
            ),
        ))
    })
}

/// A call on display `id` counted from its start until it ends, however it
/// ends: one dropped before [`CallTurn::end`], by an early return or a
/// cancelled call, still ends, so its window never stays busy.
pub(super) struct CallTurn {
    id: DisplayId,
    window: Option<u32>,
    call: Call,
    ended: bool,
}

impl CallTurn {
    pub(super) fn start_in(c: &mut Core, id: DisplayId, window: Option<u32>, call: Call) -> Self {
        settle(c);
        let now = c.elapsed_ms();
        c.displays.turns.call_start(id, window, call, now);
        Self {
            id,
            window,
            call,
            ended: false,
        }
    }

    pub(super) fn start(
        core: &Entity<Core>,
        id: DisplayId,
        window: Option<u32>,
        call: Call,
        cx: &mut AsyncApp,
    ) -> Self {
        core.update(cx, |c, _| Self::start_in(c, id, window, call))
    }

    pub(super) fn end(mut self, core: &Entity<Core>, cx: &mut AsyncApp) {
        self.ended = true;
        core.update(cx, |c, _| {
            settle(c);
            let now = c.elapsed_ms();
            c.displays
                .turns
                .call_end(self.id, self.window, self.call, now);
        });
    }
}

impl Drop for CallTurn {
    fn drop(&mut self) {
        // No Core here: the next look at the turns ends it.
        if !self.ended {
            ENDED.with(|e| {
                e.borrow_mut()
                    .push((self.id, self.window, self.call, Instant::now()))
            });
        }
    }
}

/// End the calls dropped before they ended, before anything reads the
/// turns.
pub(crate) fn settle(c: &mut Core) {
    let ended = ENDED.with(|e| std::mem::take(&mut *e.borrow_mut()));
    if ended.is_empty() {
        return;
    }
    let now = c.elapsed_ms();
    for (id, window, call, at) in ended {
        let at = now.saturating_sub(at.elapsed().as_millis() as u64);
        c.displays.turns.call_end(id, window, call, at);
    }
}

/// Display `id` says `turn` / `purpose` / `promise` for `window`, or for every window on it.
pub(super) async fn apply_turn(
    core: &Entity<Core>,
    id: DisplayId,
    window: Option<u32>,
    turn: Option<Turn>,
    purpose: Option<String>,
    promise: Promise,
    cx: &mut AsyncApp,
) {
    let here = off(cx, move || windows::on_display(id)).await;
    let changed = core.update(cx, |c, cx| {
        let now = c.elapsed_ms();
        let mut changed = false;
        for w in here
            .iter()
            .filter(|w| w.layer == 0 && window.is_none_or(|x| x == w.target.window_id))
        {
            if let Some(t) = turn {
                changed |= c.displays.turns.set_turn_with(
                    id,
                    w.target.window_id,
                    w.target.pid,
                    &w.app,
                    t,
                    promise,
                    purpose.as_deref(),
                    now,
                );
            } else if let Some(purpose) = purpose.as_deref() {
                changed |= c.displays.turns.set_purpose(
                    id,
                    w.target.window_id,
                    w.target.pid,
                    &w.app,
                    purpose,
                );
            }
        }
        // A window away from this display: only `done` means anything,
        // and gives up its return (rule 12).
        if let Some(t) = turn
            && let Some(w) = window
            && !here.iter().any(|x| x.target.window_id == w)
            && c.displays
                .turns
                .slot(w)
                .and_then(|s| s.away.as_ref())
                .is_some_and(|a| a.from == id)
        {
            changed |= c.displays.turns.set_turn(id, w, 0, "", t);
        }
        if changed {
            log::info!(
                "display {id}: turn {} for {}",
                turn.map_or("purpose", Turn::as_str),
                window.map_or("every window".to_string(), |w| format!("window {w}"))
            );
            cx.notify();
        }
        changed
    });
    if changed {
        ensure_mover(core, cx);
    }
}

/// The `turns` entries display `id` reads on this reply, put on it: a
/// `turns` key and its `turnsNote` on an object, a `turns: [...]` line at
/// the end of an error.
pub(super) fn attach(
    core: &Entity<Core>,
    id: DisplayId,
    only: Option<u32>,
    reply: &mut super::server::Reply,
    cx: &mut AsyncApp,
) {
    let entries = core.update(cx, |c, _| {
        settle(c);
        let now = c.elapsed_ms();
        c.displays.turn_entries(id, only, now)
    });
    if entries.is_empty() {
        return;
    }
    match reply {
        Ok(object) => {
            object.insert("turns".into(), window_turn::value(&entries));
            if let Some(note) = window_turn::notes(&entries) {
                object.insert("turnsNote".into(), json!(note));
            }
        }
        Err(error) => {
            if !error.message.contains("\nturns: ") {
                error.message.push('\n');
                error.message.push_str(&window_turn::line(&entries));
            }
            if let Some(note) = window_turn::notes(&entries) {
                error.message.push(' ');
                error.message.push_str(&note);
            }
        }
    }
}

/// place_window for `window`, which another live session has (rules 8,
/// 10): a place in line, kept while the call waits. The window comes when
/// the holder is done with it, marks it free or stops using it, and the
/// mover takes it here; until then, `window_pending` at `timeout`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn take_turn(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    window: windows::Window,
    held: Held,
    request_seq: Option<u64>,
    timeout: Option<f64>,
    intent: Intent,
    cx: &mut AsyncApp,
) -> Result<Map<String, Value>, ControlError> {
    let target = window.target;
    let w = target.window_id;
    let app = window.app.clone();
    let replaced_err = || {
        ControlError::failed(format!(
            "your request for the {app} window was withdrawn: you asked for another window"
        ))
    };
    let seconds = timeout.unwrap_or(120.0).clamp(0.0, 600.0);
    let until = Instant::now() + Duration::from_secs_f64(seconds);
    let initial = initial
        .or_else(|| core.read_with(cx, |c, _| c.displays.get(id).map(|d| (d.kind, d.lifetime))));
    let bundle = off(cx, move || crate::mac::app::bundle_id(target.pid)).await;
    let wait_token = core.update(cx, |c, cx| {
        if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
            return Err(super::agent::ended_during_lifetime_in(c, id, initial));
        }
        if request_seq.is_some_and(|seq| !c.is_current_window_request(id, seq)) {
            return Err(replaced_err());
        }
        if c.autonomy.protected(bundle.as_deref()) {
            return Err(ControlError::with_code(
                PROTECTED,
                format!("the {app} window belongs to a Protected App"),
            ));
        }
        // Recheck atomically with waiter registration that `held.display` is
        // still a live holder of `target`: if it ended meanwhile, route through
        // the Review Display decision instead of letting `turn_next` move an
        // ended display's window without Review consent (#414).
        if !c
            .displays
            .get(held.display)
            .is_some_and(|d| d.is_live() && d.holds(target))
        {
            return Err(ControlError::with_code(
                HOLDER_ENDED,
                format!("display {} no longer holds the {app} window", held.display),
            ));
        }
        let now = c.elapsed_ms();
        let tok =
            c.displays
                .turn_join_with_intent(w, held.display, target.pid, &app, id, intent, now);
        cx.notify();
        Ok(tok)
    })?;
    if let (Some((_, lt)), Some(seq)) = (initial, request_seq) {
        WAIT_SEQ.with(|m| m.borrow_mut().insert((w, id, lt, wait_token), seq));
    }
    log::info!(
        "display {id}: in line for window {w} ({app}), which display {} has",
        held.display
    );
    ensure_mover(core, cx);
    let mut looked = Instant::now();
    let same_live = |cx: &AsyncApp| {
        core.read_with(cx, |c, _| {
            initial.is_some_and(|(_, lifetime)| c.displays.is_same_live_display(id, lifetime))
        })
    };
    let outcome = loop {
        let (arrived, live, known, protected, moving_to_us, superseded) =
            core.read_with(cx, |c, _| {
                let slot = c.displays.turns.slot(w);
                let live = initial
                    .is_some_and(|(_, lifetime)| c.displays.is_same_live_display(id, lifetime));
                let protected = c.autonomy.protected(bundle.as_deref());
                let moving_to_us = slot.is_some_and(|s| s.moving && s.moving_to == Some(id));
                let superseded =
                    request_seq.is_some_and(|seq| !c.is_current_window_request(id, seq));
                (
                    slot.is_some_and(|s| s.holder == id && !s.moving),
                    live,
                    slot.is_some(),
                    protected,
                    moving_to_us,
                    superseded,
                )
            });
        if !live {
            break Err(super::agent::ended_during_lifetime(core, id, initial, cx));
        }
        if arrived {
            break Ok(Map::from_iter([("takenFrom".into(), json!(held.label))]));
        }
        if let Some((_, lt)) = initial
            && let Some(failed) = FAILED.with(|f| f.borrow_mut().remove(&(w, id, lt, wait_token)))
        {
            break Err(match failed {
                Failed::Error(message) => ControlError::failed(message),
                Failed::Protected(message) => ControlError::with_code(PROTECTED, message),
            });
        }
        if superseded && !moving_to_us {
            break Err(replaced_err());
        }
        if protected && !moving_to_us {
            break Err(ControlError::with_code(
                PROTECTED,
                format!("the {app} window belongs to a Protected App"),
            ));
        }
        if !known {
            break Err(ControlError::not_found(format!(
                "the {app} window is no longer with another session; call place_window again"
            )));
        }
        if looked.elapsed() >= Duration::from_secs(2) {
            looked = Instant::now();
            let gone = off(cx, move || windows::find(w).is_none()).await;
            if !same_live(cx) {
                break Err(super::agent::ended_during_lifetime(core, id, initial, cx));
            }
            if gone {
                core.update(cx, |c, _| c.displays.turns.forget(w));
                break Err(ControlError::not_found(format!(
                    "the {app} window closed while you waited for it"
                )));
            }
        }
        if Instant::now() >= until {
            if !same_live(cx) {
                break Err(super::agent::ended_during_lifetime(core, id, initial, cx));
            }
            let entries = core.update(cx, |c, _| {
                let now = c.elapsed_ms();
                c.displays.turn_entries(id, Some(w), now)
            });
            let mut message = format!(
                "the {app} window is with another agent session, which is using it. It moves to you when that session is done with it, marks it free, or has not used it for 30 s. Repeat place_window, or do other work first. Nobody asks the user, so don't ask them to quit the app"
            );
            if !entries.is_empty() {
                message.push('\n');
                message.push_str(&window_turn::line(&entries));
            }
            break Err(ControlError::with_code("window_pending", message));
        }
        cx.background_executor().timer(TICK).await;
    };
    core.update(cx, |c, cx| {
        if initial.is_some_and(|(_, lt)| c.displays.get(id).is_some_and(|d| d.lifetime == lt)) {
            let now = c.elapsed_ms();
            if c.displays.turns.leave_call_token(w, id, wait_token, now) {
                reconcile_ended_handovers(c, cx);
                cx.notify();
            }
        }
    });
    if let Some((_, lt)) = initial {
        FAILED.with(|f| f.borrow_mut().remove(&(w, id, lt, wait_token)));
        WAIT_SEQ.with(|m| m.borrow_mut().remove(&(w, id, lt, wait_token)));
    }
    outcome
}

/// The user's words name the window (rule 17): it moves now, in any state,
/// once an input call in flight has ended. It does not come back.
pub(super) async fn user_move(
    core: &Entity<Core>,
    id: DisplayId,
    to_initial: Option<(crate::model::DisplayKind, u64)>,
    window: &windows::Window,
    held: &Held,
    cx: &mut AsyncApp,
) -> Result<Map<String, Value>, ControlError> {
    let target = window.target;
    let w = target.window_id;
    let to_initial = to_initial
        .or_else(|| core.read_with(cx, |c, _| c.displays.get(id).map(|d| (d.kind, d.lifetime))));
    let wait_token = core.update(cx, |c, _| {
        if !to_initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
            return Err(super::agent::ended_during_lifetime_in(c, id, to_initial));
        }
        let now = c.elapsed_ms();
        Ok(c.displays
            .turn_join(w, held.display, target.pid, &window.app, id, now))
    })?;
    let moved = match inputs_done(core, held.display, w, cx).await {
        Ok(()) => {
            super::agent::transfer_window(
                core,
                held.display,
                &held.label,
                id,
                to_initial,
                target,
                &window.app,
                Why::User,
                None,
                cx,
            )
            .await
        }
        Err(e) => Err(e),
    };
    if moved.is_err() {
        core.update(cx, |c, cx| {
            if to_initial
                .is_some_and(|(_, lt)| c.displays.get(id).is_some_and(|d| d.lifetime == lt))
            {
                let now = c.elapsed_ms();
                if c.displays.turns.leave_call_token(w, id, wait_token, now) {
                    reconcile_ended_handovers(c, cx);
                    cx.notify();
                }
            }
        });
    }
    moved
}

/// How long a move on the user's word waits for the holder's input call
/// to end.
const INPUT_WAIT: Duration = Duration::from_secs(60);

/// Wait for display `holder`'s input calls on window `w` to end (rule 2):
/// no call that sends input is cut short. `window_pending` after
/// [`INPUT_WAIT`]; the move itself checks again in its own step.
pub(super) async fn inputs_done(
    core: &Entity<Core>,
    holder: DisplayId,
    w: u32,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    let until = Instant::now() + INPUT_WAIT;
    loop {
        let busy = core.update(cx, |c, _| {
            settle(c);
            c.displays.turns.usage_of(holder, w).inputs > 0
        });
        if !busy {
            return Ok(());
        }
        if Instant::now() >= until {
            return Err(ControlError::with_code(
                "window_pending",
                format!(
                    "window {w} is still taking input from the agent session that has it, after {} s. Repeat place_window once it is done",
                    INPUT_WAIT.as_secs()
                ),
            ));
        }
        cx.background_executor().timer(TICK).await;
    }
}

/// Start the mover unless it runs.
pub(super) fn ensure_mover(core: &Entity<Core>, cx: &mut AsyncApp) {
    if MOVING.with(Cell::get) {
        return;
    }
    MOVING.with(|m| m.set(true));
    let core = core.clone();
    cx.spawn(async move |cx: &mut AsyncApp| {
        mover(&core, cx).await;
        MOVING.with(|m| m.set(false));
    })
    .detach();
}

/// Every window due to move goes, one at a time, while any window is away
/// or wanted.
async fn mover(core: &Entity<Core>, cx: &mut AsyncApp) {
    loop {
        cx.background_executor().timer(TICK).await;
        let (due, active) = core.update(cx, |c, cx| {
            settle(c);
            let now = c.elapsed_ms();
            c.displays.turns.prune(now);
            reconcile_ended_handovers(c, cx);
            (c.displays.turn_due(now), c.displays.turns.active())
        });
        for (window, from, next) in due {
            let (to, why, back) = match next {
                Next::To(to, why) => (to, why, false),
                Next::Back(to, why) => (to, why, true),
                Next::Stay => continue,
            };
            let (to_initial, expected_slot_id, expected_waiter_token) =
                core.read_with(cx, |c, _| {
                    (
                        c.displays.get(to).map(|d| (d.kind, d.lifetime)),
                        c.displays.turns.slot_id(window),
                        c.displays.turns.waiter_token(window, to),
                    )
                });
            let request_seq = (!back)
                .then(|| {
                    to_initial
                        .zip(expected_waiter_token)
                        .and_then(|((_, lt), tok)| {
                            WAIT_SEQ.with(|m| m.borrow().get(&(window, to, lt, tok)).copied())
                        })
                })
                .flatten();
            let moved = move_window(
                core,
                window,
                from,
                to,
                to_initial,
                why,
                next,
                request_seq,
                cx,
            )
            .await;
            if let Err(e) = &moved
                && e.code == NOT_DUE
            {
                log::info!(
                    "turn: window {window} stays on display {from}: {}",
                    e.message
                );
                continue;
            }
            if let Err(ControlError { code, message, .. }) = moved {
                log::warn!(
                    "turn: window {window} could not move from display {from} to display {to}: {message}"
                );
                core.update(cx, |c, cx| {
                    let same_to = to_initial.is_some_and(|(_, lt)| {
                        c.displays.get(to).is_some_and(|d| d.lifetime == lt)
                    });
                    if back {
                        // It stays with its taker by today's rules, unless
                        // its turn slot went or was replaced meanwhile (Take Back)
                        // or `to` changed.
                        if same_to
                            && expected_slot_id
                                .is_some_and(|sid| c.displays.turns.slot_id(window) == Some(sid))
                        {
                            c.displays.turns.set_turn(to, window, 0, "", Turn::Done);
                        }
                    } else if let Some((_, lt)) = to_initial
                        && let Some(tok) = expected_waiter_token
                        && same_to
                        && c.displays
                            .turns
                            .leave_call_token(window, to, tok, c.elapsed_ms())
                    {
                        let failed = if code == PROTECTED {
                            Failed::Protected(message)
                        } else {
                            Failed::Error(message)
                        };
                        FAILED.with(|f| f.borrow_mut().insert((window, to, lt, tok), failed));
                    }
                    reconcile_ended_handovers(c, cx);
                    cx.notify();
                });
            }
        }
        if !active {
            return;
        }
    }
}

/// A move the mover picked that no longer stands when it starts.
pub(super) const NOT_DUE: &str = "not_due";
/// A queued Window Turn waiter can no longer move a Protected App because
/// `No restrictions` turned off while waiting (#414).
pub(super) const PROTECTED: &str = "protected_app";
/// The source display ended or stopped holding the window before the Window
/// Turn waiter registered (#414).
pub(super) const HOLDER_ENDED: &str = "holder_ended";

/// One move of `window` from display `from`, which has it, to `to`, as
/// the mover picked it (`next`).
#[allow(clippy::too_many_arguments)]
async fn move_window(
    core: &Entity<Core>,
    window: u32,
    from: DisplayId,
    to: DisplayId,
    to_initial: Option<(crate::model::DisplayKind, u64)>,
    why: Why,
    next: Next,
    request_seq: Option<u64>,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    let (target, app, label) = core
        .read_with(cx, |c, _| {
            let slot = c.displays.turns.slot(window)?;
            let label = c.displays.get(from).map(|d| d.label())?;
            Some((
                WindowTarget {
                    pid: slot.pid,
                    window_id: window,
                },
                slot.app.clone(),
                label,
            ))
        })
        .ok_or_else(|| ControlError::with_code(NOT_DUE, "it has no turn any more"))?;
    super::agent::transfer_window_with_seq(
        core,
        from,
        &label,
        to,
        to_initial,
        target,
        &app,
        why,
        Some(next),
        request_seq,
        cx,
    )
    .await
    .map(|_| ())
}

/// Display `id` ended (rules 10, 13, 14, 19): its place in every line and
/// the windows away from it go; a window it took on a visit, or one a
/// session waits for, is moved on by the mover instead of going home.
/// Returns those windows, which stay out of the Handovers it sends home.
pub fn display_ended(core: &mut Core, id: DisplayId) -> Vec<u32> {
    settle(core);
    core.displays.turns.display_ended(id);
    let due = core.displays.turn_leaving(id);
    if !due.is_empty() {
        log::info!("display {id}: windows {due:?} move on by turn as it ends");
    }
    due
}

/// Return any Handover on an ended display whose end-of-display return was
/// deferred only because a Window Turn was due or in flight (#414).
pub(crate) fn reconcile_ended_handovers(c: &mut Core, cx: &mut gpui::Context<Core>) {
    c.return_deferred_end_handovers(cx);
}

/// Kick the mover from a model change outside a call.
pub fn kick(core: &Entity<Core>, cx: &mut AsyncApp) {
    ensure_mover(core, cx);
}
