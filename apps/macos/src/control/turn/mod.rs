//! Window Turn on the platform (ADR 0030): what each call does to the
//! windows it names, the `turn` a call carries, the `turns` entries a
//! reply carries, and the moves `window_turn` decides.
//!
//! The model decides; this side counts calls, moves windows one at a time
//! with `agent::transfer_window`, and answers `place_window` for a window
//! another live session has.

use super::off;
use super::server::ControlError;
use crate::core::Core;
use crate::mac::windows;
use crate::model::DisplayId;
use agent_screen_model::window_turn::{self, Call, Intent, Promise, Turn};
use gpui::{AsyncApp, Entity};
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::time::Instant;

mod delivery;

pub(super) use delivery::{
    HOLDER_ENDED, NOT_DUE, PROTECTED, ensure_mover, fail_moves, inputs_done, pending,
    take_failed_move, take_turn, user_move,
};

/// A call dropped before [`CallTurn::end`]: its display, window, kind and
/// when.
type Dropped = (DisplayId, Option<u32>, Call, Instant);

thread_local! {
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
/// on a visit: it fails at once with the entry (`place_window` and
/// `wait_for_change` excepted, which the caller leaves out).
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
                    .push((self.id, self.window, self.call, Instant::now()));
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
        let at = now.saturating_sub(crate::num::millis(at.elapsed()));
        c.displays.turns.call_end(id, window, call, at);
    }
}

/// Display `id` says `turn` / `purpose` / `promise` for `window`, or for every window on it.
/// A named window the display has no say in changes nothing, checked in
/// the same step as the change: the error names the display that has it
/// (#542).
pub(super) async fn apply_turn(
    core: &Entity<Core>,
    id: DisplayId,
    window: Option<u32>,
    turn: Option<Turn>,
    purpose: Option<String>,
    promise: Promise,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    let here = off(cx, move || windows::on_display(id)).await;
    let changed = core.update(cx, |c, cx| {
        settle(c);
        // The window list came from before this step: a window with a
        // turn is checked by its turn as it stands now.
        if let Some(w) = window
            && (c.displays.turns.slot(w).is_some()
                || !here.iter().any(|x| x.layer == 0 && x.target.window_id == w))
            && let Err(no) = c.displays.turn_say(id, w)
        {
            return Err(ControlError::not_found(no.message(w, id)));
        }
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
            tracing::info!(
                "display {id}: turn {} for {}",
                turn.map_or("purpose", Turn::as_str),
                window.map_or_else(|| "every window".to_string(), |w| format!("window {w}"))
            );
            cx.notify();
        }
        Ok(changed)
    })?;
    if changed {
        ensure_mover(core, cx);
    }
    Ok(())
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
        Err(error) => put_on_error(error, &entries),
    }
}

/// The `entries` a reply reads, put on its error: merged into the ones the
/// error already carries, as a timeout's (#542), and as a text line.
pub(super) fn put_on_error(error: &mut ControlError, entries: &[window_turn::Entry]) {
    // The text line stays for an older `AgentScreen mcp`; a newer one
    // reads the fields and adds no second line.
    if !error.message.contains("\nturns: ") {
        error.message.push('\n');
        error.message.push_str(&window_turn::line(entries));
    }
    if let Some(note) = window_turn::notes(entries) {
        error.message.push(' ');
        error.message.push_str(&note);
    }
    window_turn::merge(&mut error.turns, entries);
}

/// Display `id` ended (rules 10, 13, 14, 19): its place in every line and
/// the windows away from it go; a window it took on a visit, or one a
/// session waits for, is moved on by the mover instead of going home.
/// Returns those windows, which stay out of the Handovers it sends home.
pub(crate) fn display_ended(core: &mut Core, id: DisplayId) -> Vec<u32> {
    settle(core);
    core.displays.turns.display_ended(id);
    let due = core.displays.turn_leaving(id);
    if !due.is_empty() {
        tracing::info!("display {id}: windows {due:?} move on by turn as it ends");
    }
    due
}

/// Return any Handover on an ended display whose end-of-display return was
/// deferred only because a Window Turn was due or in flight (#414).
pub(crate) fn reconcile_ended_handovers(c: &mut Core, cx: &mut gpui::Context<Core>) {
    c.return_deferred_end_handovers(cx);
}

/// Kick the mover from a model change outside a call.
pub(crate) fn kick(core: &Entity<Core>, cx: &mut AsyncApp) {
    ensure_mover(core, cx);
}
