use super::{
    AsyncApp, ControlError, Core, DisplayId, Entity, Intent, Map, Value, json, off,
    reconcile_ended_handovers, settle, window_turn, windows,
};
use crate::model::WindowTarget;
use agent_screen_model::held::Held;
use agent_screen_model::window_turn::wait::{Seen, Wake, wait_secs, wake};
use agent_screen_model::window_turn::{Next, Turn, Why};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// How often the mover looks for a window due to move.
const TICK: Duration = Duration::from_millis(250);

enum Failed {
    Error(String),
    Protected(String),
}

thread_local! {
    /// The mover runs.
    static MOVING: Cell<bool> = const { Cell::new(false) };
    /// Moves of the mover still to fail, from the e2e instance's `debugTurn`.
    static FAIL_MOVES: Cell<u32> = const { Cell::new(0) };
    /// The `place_window` calls waiting in line, by `(window, waiter,
    /// display_lifetime, wait_token)`: a failed move is published only to
    /// a call still here (#503, #513).
    static CALLS: RefCell<HashSet<(u32, DisplayId, u64, u64)>> =
        RefCell::new(HashSet::new());
    /// A move to a waiter that failed, by `(window, waiter, display_lifetime, wait_token)`:
    /// only the exact matching `place_window` call consumes or clears it.
    static FAILED: RefCell<HashMap<(u32, DisplayId, u64, u64), Failed>> =
        RefCell::new(HashMap::new());
    /// Active display request sequence owned by a queued `take_turn` waiter so
    /// `Transfer` and the move lane enforce supersession (#414).
    static WAIT_SEQ: RefCell<HashMap<(u32, DisplayId, u64, u64), u64>> =
        RefCell::new(HashMap::new());
}

/// `place_window` for `window`, which another live session has (rules 8,
/// 10): a place in line, kept while the call waits. The window comes when
/// the holder is done with it, marks it free or stops using it, and the
/// mover takes it here; until then, `window_pending` at `timeout`.
#[expect(
    clippy::too_many_arguments,
    reason = "window-turn acquisition threads core, display, session, target, and timeout state"
)]
pub(in crate::control) async fn take_turn(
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
    let until = Instant::now() + Duration::from_secs_f64(wait_secs(timeout));
    let initial = initial
        .or_else(|| core.read_with(cx, |c, _| c.displays.get(id).map(|d| (d.kind, d.lifetime))));
    let bundle = off(cx, move || crate::mac::app::bundle_id(target.pid)).await;
    let wait_token = core.update(cx, |c, cx| {
        if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
            return Err(crate::control::agent::ended_during_lifetime_in(
                c, id, initial,
            ));
        }
        if request_seq.is_some_and(|seq| !c.is_current_window_request(id, seq)) {
            return Err(withdrawn_error(&app));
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
    if let Some((_, lt)) = initial {
        CALLS.with(|m| m.borrow_mut().insert((w, id, lt, wait_token)));
        if let Some(seq) = request_seq {
            WAIT_SEQ.with(|m| m.borrow_mut().insert((w, id, lt, wait_token), seq));
        }
    }
    tracing::info!(
        "display {id}: in line for window {w} ({app}), which display {} has",
        held.display
    );
    ensure_mover(core, cx);
    let waiter = Waiter {
        id,
        initial,
        w,
        wait_token,
        request_seq,
        until,
    };
    let mut looked = Instant::now();
    let outcome = loop {
        let seen = core.read_with(cx, |c, _| waiter.seen(c, bundle.as_deref()));
        match wake(seen) {
            Wake::Wait => {}
            Wake::Arrived => break Ok(Map::from_iter([("takenFrom".into(), json!(held.label))])),
            ended => break Err(waiter.error(core, ended, seen, &app, cx)),
        }
        if looked.elapsed() >= Duration::from_secs(2) {
            looked = Instant::now();
            if let Some(error) = lost_window(core, id, initial, w, &app, cx).await {
                break Err(error);
            }
            // Check again at once: the window may have landed, a move to
            // this call failed, or the timeout passed during the lookup.
            continue;
        }
        cx.background_executor().timer(TICK).await;
    };
    leave_line(core, id, initial, (w, wait_token), cx);
    outcome
}

async fn lost_window(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    w: u32,
    app: &str,
    cx: &mut AsyncApp,
) -> Option<ControlError> {
    // A window that moves may be off screen for a moment: look only while
    // its turn stays put, and count a miss only if it still does (#501,
    // #502).
    let look = core.read_with(cx, |c, _| c.displays.turns.look_start(w))?;
    // Look up this id directly. The on-screen list omits hidden and
    // minimized windows, which still have a place in line (#521).
    let pid = off(cx, move || crate::mac::cg::listed(w).map(|info| info.pid)).await;
    let live = core.read_with(cx, |c, _| {
        initial.is_some_and(|(_, lifetime)| c.displays.is_same_live_display(id, lifetime))
    });
    if !live {
        return Some(crate::control::agent::ended_during_lifetime(
            core, id, initial, cx,
        ));
    }
    if !core.update(cx, |c, _| c.displays.turns.forget_if_missing(w, look, pid)) {
        return None;
    }
    Some(ControlError::not_found(format!(
        "the {app} window closed while you waited for it"
    )))
}

/// A `place_window` call waiting in line for window `w`.
#[derive(Clone, Copy)]
struct Waiter {
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    w: u32,
    wait_token: u64,
    request_seq: Option<u64>,
    until: Instant,
}

impl Waiter {
    /// The call's key in `CALLS`, `FAILED` and `WAIT_SEQ`.
    fn key(self) -> Option<(u32, DisplayId, u64, u64)> {
        self.initial
            .map(|(_, lt)| (self.w, self.id, lt, self.wait_token))
    }

    /// Where the call stands in line, for [`wake`].
    fn seen(self, c: &Core, bundle: Option<&str>) -> Seen {
        let (id, w) = (self.id, self.w);
        let slot = c.displays.turns.slot(w);
        let deadline =
            crate::num::millis(self.until.saturating_duration_since(c.started_at_instant()));
        Seen {
            live: self
                .initial
                .is_some_and(|(_, lifetime)| c.displays.is_same_live_display(id, lifetime)),
            arrived: c.displays.turn_landed_by(w, id, deadline),
            failed: self
                .key()
                .is_some_and(|k| FAILED.with(|f| f.borrow().contains_key(&k))),
            superseded: self
                .request_seq
                .is_some_and(|seq| !c.is_current_window_request(id, seq)),
            protected: c.autonomy.protected(bundle),
            moving_to_us: c.displays.turns.moving_to(w, id),
            replaced_by: c.displays.turns.replaced_by(w, self.wait_token),
            known: slot.is_some(),
            due: Instant::now() >= self.until,
        }
    }

    /// The error a check that ends the call with `wake` answers.
    fn error(
        self,
        core: &Entity<Core>,
        wake: Wake,
        seen: Seen,
        app: &str,
        cx: &mut AsyncApp,
    ) -> ControlError {
        let (id, w) = (self.id, self.w);
        match wake {
            Wake::Ended => crate::control::agent::ended_during_lifetime(core, id, self.initial, cx),
            Wake::Failed => {
                match self
                    .key()
                    .and_then(|k| FAILED.with(|f| f.borrow_mut().remove(&k)))
                {
                    Some(Failed::Protected(message)) => ControlError::with_code(PROTECTED, message),
                    Some(Failed::Error(message)) => ControlError::failed(message),
                    None => ControlError::failed(format!("the {app} window could not move to you")),
                }
            }
            Wake::Replaced => withdrawn_error(app),
            // Another display of this session asked for the window: the
            // place in line is that display's now, and the window goes
            // there (#500).
            Wake::ReplacedBy(to) => replaced_by_error(app, w, to),
            Wake::Unknown => ControlError::not_found(format!(
                "the {app} window is no longer with another session; call place_window again"
            )),
            Wake::Pending => pending(core, app, w, id, seen.protected && !seen.moving_to_us, cx),
            Wake::Protected => ControlError::with_code(
                PROTECTED,
                format!("the {app} window belongs to a Protected App"),
            ),
            // The loop answers these itself and never passes them here.
            Wake::Arrived | Wake::Wait => pending(core, app, w, id, false, cx),
        }
    }
}

use crate::control::agent::withdrawn_error;

/// Another display of this session took the call's place (#500).
fn replaced_by_error(app: &str, w: u32, to: DisplayId) -> ControlError {
    ControlError::failed(format!(
        "your session asked for the {app} window (window_id {w}) again from display {to}, which took this call's place in line. The window goes to display {to}, not here, when that call gets it. To have it here instead, call place_window on this display again"
    ))
}

/// The `window_pending` answer display `id`'s call for window `w` gives
/// at its queue timeout, from [`timeout_message`]. `protected`: the
/// window's app is a Protected App now.
pub(in crate::control) fn pending(
    core: &Entity<Core>,
    app: &str,
    w: u32,
    id: DisplayId,
    protected: bool,
    cx: &mut AsyncApp,
) -> ControlError {
    core.update(cx, |c, _| {
        let now = c.elapsed_ms();
        timeout_error(&mut c.displays, app, w, id, protected, now)
    })
}

fn leave_line(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    (w, wait_token): (u32, u64),
    cx: &mut AsyncApp,
) {
    core.update(cx, |c, cx| {
        if initial.is_some_and(|(_, lt)| c.displays.get(id).is_some_and(|d| d.lifetime == lt)) {
            let now = c.elapsed_ms();
            if c.displays.turns.leave_call_token(w, id, wait_token, now) {
                reconcile_ended_handovers(c, cx);
                cx.notify();
            }
        }
        c.displays.turns.call_done(w, wait_token);
    });
    if let Some((_, lt)) = initial {
        CALLS.with(|m| m.borrow_mut().remove(&(w, id, lt, wait_token)));
        FAILED.with(|f| f.borrow_mut().remove(&(w, id, lt, wait_token)));
        WAIT_SEQ.with(|m| m.borrow_mut().remove(&(w, id, lt, wait_token)));
    }
}

/// The `window_pending` error with [`timeout_message`]'s text, carrying the
/// entries it read as fields too: they were this session's news once, and
/// a later read on the reply no longer has them (#542).
pub(super) fn timeout_error<T>(
    displays: &mut agent_screen_model::model::Displays<T>,
    app: &str,
    w: u32,
    id: DisplayId,
    protected: bool,
    now_ms: u64,
) -> ControlError {
    let (message, entries) = timeout_message(displays, app, w, id, protected, now_ms);
    let mut error = ControlError::with_code("window_pending", message);
    error.turns = entries;
    error
}

fn timeout_message<T>(
    displays: &mut agent_screen_model::model::Displays<T>,
    app: &str,
    w: u32,
    id: DisplayId,
    protected: bool,
    now_ms: u64,
) -> (String, Vec<window_turn::Entry>) {
    let mut message = if displays.turn_landed(w, id) {
        format!(
            "the {app} window (window_id {w}) arrived after the timeout. To apply its frame, call place_window again with window_id {w} and your other arguments (display_id, x, y, width, height)"
        )
    } else if displays.turns.arriving(w, id) {
        format!(
            "the {app} window (window_id {w}) is moving to your display. In about 3 s, call place_window again with window_id {w} and your other arguments (display_id, x, y, width, height), not the app name: it returns once the window is yours and applies any x, y, width and height, or puts you back in line if the move failed"
        )
    } else if protected {
        format!(
            "the {app} window belongs to a Protected App, and your timeout passed. Call place_window again to ask the user for it on a card, or do other work first"
        )
    } else {
        format!(
            "the {app} window is with another agent session, which is using it. It moves to you when that session is done with it, marks it free, or has not used it for 30 s. Repeat place_window, or do other work first. Nobody asks the user, so don't ask them to quit the app"
        )
    };
    let entries = displays.turn_entries(id, Some(w), now_ms);
    if !entries.is_empty() {
        message.push('\n');
        message.push_str(&window_turn::line(&entries));
    }
    (message, entries)
}

/// The user's words name the window (rule 17): it moves now, in any state,
/// once an input call in flight has ended. It does not come back.
pub(in crate::control) async fn user_move(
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
            return Err(crate::control::agent::ended_during_lifetime_in(
                c, id, to_initial,
            ));
        }
        let now = c.elapsed_ms();
        Ok(c.displays
            .turn_join(w, held.display, target.pid, &window.app, id, now))
    })?;
    let moved = async {
        inputs_done(core, held.display, w, cx).await?;
        crate::control::agent::Transfer {
            core,
            from: held.display,
            label: &held.label,
            to: id,
            to_initial,
            target,
            app: &window.app,
            why: Why::User,
            due: None,
            request_seq: None,
            auto_review: false,
        }
        .run(cx)
        .await
    }
    .await;
    core.update(cx, |c, cx| {
        if moved.is_err()
            && to_initial
                .is_some_and(|(_, lt)| c.displays.get(id).is_some_and(|d| d.lifetime == lt))
        {
            let now = c.elapsed_ms();
            if c.displays.turns.leave_call_token(w, id, wait_token, now) {
                reconcile_ended_handovers(c, cx);
                cx.notify();
            }
        }
        c.displays.turns.call_done(w, wait_token);
    });
    moved
}

/// How long a move on the user's word waits for the holder's input call
/// to end.
const INPUT_WAIT: Duration = Duration::from_secs(60);

/// Wait for display `holder`'s input calls on window `w` to end (rule 2):
/// no call that sends input is cut short. `window_pending` after
/// [`INPUT_WAIT`]; the move itself checks again in its own step.
pub(in crate::control) async fn inputs_done(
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
pub(in crate::control) fn ensure_mover(core: &Entity<Core>, cx: &mut AsyncApp) {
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
                tracing::info!(
                    "turn: window {window} stays on display {from}: {}",
                    e.message
                );
                continue;
            }
            if let Err(ControlError { code, message, .. }) = moved {
                tracing::warn!(
                    "turn: window {window} could not move from display {from} to display {to}: {message}"
                );
                let failed = if code == PROTECTED {
                    Failed::Protected(message)
                } else {
                    Failed::Error(message)
                };
                core.update(cx, |c, cx| {
                    let same_to = to_initial.is_some_and(|(_, lt)| {
                        c.displays.get(to).is_some_and(|d| d.lifetime == lt)
                    });
                    // It stays with its taker by today's rules, unless its
                    // turn slot went or was replaced meanwhile (Take Back) or
                    // `to` changed.
                    if back
                        && same_to
                        && expected_slot_id
                            .is_some_and(|sid| c.displays.turns.slot_id(window) == Some(sid))
                    {
                        c.displays.turns.set_turn(to, window, 0, "", Turn::Done);
                    }
                    if same_to
                        && let Some((_, lt)) = to_initial
                        && let Some(tok) = expected_waiter_token
                    {
                        publish_failure(c, (window, to, lt, tok), failed);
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

/// The call `to` waited in line with as the move started answers the
/// failure, a return included (#503), while it still runs and no other
/// display of its session took its place (#500). A call that already
/// returned gets nothing: its next call joins the line again (#513). The
/// rollback may have ended the call's turn in line already.
fn publish_failure(c: &mut Core, key: (u32, DisplayId, u64, u64), failed: Failed) {
    let (window, to, _, tok) = key;
    if CALLS.with(|m| m.borrow().contains(&key))
        && c.displays.turns.replaced_by(window, tok).is_none()
    {
        let now = c.elapsed_ms();
        let _ = c.displays.turns.leave_call_token(window, to, tok, now);
        FAILED.with(|f| f.borrow_mut().insert(key, failed));
    } else {
        tracing::info!(
            "turn: display {to} has no call of its own waiting for window {window}; the failure stays in the log"
        );
    }
}

/// The mover's next `n` moves fail before the window moves, and roll
/// back as a failed placement does: `debugTurn`'s `failMoves`, for the e2e
/// instance.
pub(in crate::control) fn fail_moves(n: u32) {
    FAIL_MOVES.with(|f| f.set(n));
}

/// Whether this move of the mover is one `debugTurn` asked to fail.
pub(in crate::control) fn take_failed_move() -> bool {
    FAIL_MOVES.with(|f| {
        let n = f.get();
        f.set(n.saturating_sub(1));
        n > 0
    })
}

/// A move the mover picked that no longer stands when it starts.
pub(in crate::control) const NOT_DUE: &str = "not_due";
/// A queued Window Turn waiter can no longer move a Protected App because
/// `No restrictions` turned off while waiting (#414).
pub(in crate::control) const PROTECTED: &str = "protected_app";
/// The source display ended or stopped holding the window before the Window
/// Turn waiter registered (#414).
pub(in crate::control) const HOLDER_ENDED: &str = "holder_ended";

/// One move of `window` from display `from`, which has it, to `to`, as
/// the mover picked it (`next`).
#[expect(
    clippy::too_many_arguments,
    reason = "turn window move threads core, display, session, target, and layout metadata"
)]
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
            let label = c
                .displays
                .get(from)
                .map(agent_screen_model::model::Display::label)?;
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
    crate::control::agent::Transfer {
        core,
        from,
        label: &label,
        to,
        to_initial,
        target,
        app: &app,
        why,
        due: Some(next),
        request_seq,
        auto_review: false,
    }
    .run(cx)
    .await
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_screen_model::model::{Displays, Origin, Owner};

    fn owner(key: &str, connection: u64) -> Owner {
        Owner {
            session_key: key.into(),
            client: "Codex".into(),
            title: key.into(),
            connection,
        }
    }

    /// Display 7 holds `WeCom` and Notes; display 8 waits in line for `WeCom`.
    fn holder_and_asker() -> Displays<()> {
        let mut d: Displays<()> = Displays::default();
        d.add(7, "d7".into(), (800.0, 600.0), Some(owner("holder", 1)), ());
        d.add(8, "d8".into(), (800.0, 600.0), Some(owner("asker", 2)), ());
        d.get_mut(7).unwrap().claim(WECOM, Origin::Launched, None);
        d.get_mut(7).unwrap().claim(NOTES, Origin::Launched, None);
        d.turn_join(123, 7, 30, "WeCom", 8, 0);
        // Notes moves to display 8: news display 8 has not read yet.
        let moved = d
            .turn_transfer_on_review(7, 8, NOTES, "Notes", 10, false)
            .unwrap();
        assert!(d.turn_moved_if(456, 8, Why::Done, None, 20, moved.move_token, None));
        d.finish_transfer(&moved);
        d
    }

    const WECOM: WindowTarget = WindowTarget {
        pid: 30,
        window_id: 123,
    };
    const NOTES: WindowTarget = WindowTarget {
        pid: 31,
        window_id: 456,
    };

    #[test]
    fn regression_529_a_repeat_cannot_frame_a_provisional_record() {
        let mut d = holder_and_asker();
        let moved = d
            .turn_transfer_on_review(7, 8, WECOM, "WeCom", 10, false)
            .unwrap();
        let token = moved.move_token.unwrap();
        assert!(d.get(8).unwrap().records.contains_key(&123));
        let err = super::super::check_existing(&mut d, 8, 123, 20).unwrap_err();
        assert_eq!(err.code, "window_pending");
        assert_eq!(repeat_id(&err.message), 123);
        d.undo_transfer(moved);
        d.turns.stop_moving(123, token);
        assert!(!d.get(8).unwrap().records.contains_key(&123));
        super::super::check_existing(&mut d, 7, 123, 30).unwrap();
    }

    /// The repeat call's `window_id`, read from the arriving answer.
    fn repeat_id(message: &str) -> i64 {
        message
            .split("call place_window again with window_id ")
            .nth(1)
            .and_then(|rest| rest.split(' ').next())
            .and_then(|n| n.parse().ok())
            .expect(message)
    }

    /// Display 8 asked for `WeCom` by app name and timed out while it was
    /// moving there: the answer names the window, says to repeat the call
    /// by `window_id`, and carries Notes' unread news once.
    #[test]
    fn the_arriving_answer_keeps_the_window_id_and_other_windows_news() {
        let mut d = holder_and_asker();
        let moved = d
            .turn_transfer_on_review(7, 8, WECOM, "WeCom", 30, false)
            .unwrap();
        let (message, _) = timeout_message(&mut d, "WeCom", 123, 8, false, 40);
        assert_eq!(repeat_id(&message), 123, "{message}");
        assert!(
            message.contains("(display_id, x, y, width, height)"),
            "{message}"
        );
        assert!(message.contains("\"w\":456"), "{message}");
        assert!(
            d.turn_entries(8, Some(123), 50)
                .iter()
                .all(|e| e.ev.is_none())
        );
        assert!(d.turn_moved_if(123, 8, Why::Done, None, 55, moved.move_token, None));
        d.finish_transfer(&moved);
        let (late, _) = timeout_message(&mut d, "WeCom", 123, 8, false, 60);
        assert!(late.contains("arrived after the timeout"), "{late}");
        assert_eq!(repeat_id(&late), 123);
    }

    /// The timeout reads Notes' news for display 8, and the reply's later
    /// read no longer has it: the error's fields keep it, with its `why`,
    /// and it shows once in the fields and once in the text (#542).
    #[test]
    fn the_timeouts_news_rides_on_the_errors_fields_once() {
        let mut d = holder_and_asker();
        let mut error = timeout_error(&mut d, "WeCom", 123, 8, false, 40);
        let later = d.turn_entries(8, Some(123), 50);
        assert!(later.iter().all(|e| e.ev.is_none()), "{later:?}");
        super::super::put_on_error(&mut error, &later);
        let wire = error.into_wire();
        let turns = wire["turns"].to_string();
        assert_eq!(turns.matches(r#""ev""#).count(), 1, "{turns}");
        assert!(
            wire["turns"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["w"] == 456 && e["ev"].is_string() && e["why"].is_string()),
            "{turns}"
        );
        let message = wire["message"].as_str().unwrap();
        assert_eq!(message.matches(r#""ev""#).count(), 1, "{message}");
    }

    /// Still in line at the timeout: the usual `window_pending`, no `window_id`.
    #[test]
    fn a_call_in_line_at_the_timeout_gets_the_usual_answer() {
        let mut d = holder_and_asker();
        let (message, _) = timeout_message(&mut d, "WeCom", 123, 8, false, 40);
        assert!(message.contains("with another agent session"), "{message}");
        assert!(!message.contains("window_id"), "{message}");
    }

    /// A Protected App's window at the timeout: the repeat asks the user on
    /// a card, so the answer doesn't say nobody asks them (#509).
    #[test]
    fn a_protected_app_at_the_timeout_says_the_repeat_asks_the_user() {
        let mut d = holder_and_asker();
        let (message, _) = timeout_message(&mut d, "WeCom", 123, 8, true, 40);
        assert!(message.contains("Protected App"), "{message}");
        assert!(message.contains("on a card"), "{message}");
        assert!(!message.contains("Nobody asks the user"), "{message}");
    }
}
