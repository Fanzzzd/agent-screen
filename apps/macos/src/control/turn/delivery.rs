use super::{
    AsyncApp, ControlError, Core, DisplayId, Entity, Intent, Map, Value, json, off,
    reconcile_ended_handovers, settle, window_turn, windows,
};
use crate::model::WindowTarget;
use agent_screen_model::held::Held;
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
    /// A move to a waiter that failed, by `(window, waiter, display_lifetime, wait_token)`:
    /// only the exact matching `place_window` call consumes or clears it.
    static FAILED: RefCell<HashMap<(u32, DisplayId, u64, u64), Failed>> =
        RefCell::new(HashMap::new());
    /// Active display request sequence owned by a queued `take_turn` waiter so
    /// the mover enforces supersession inside `transfer_window` and the move
    /// lane (#414).
    static WAIT_SEQ: RefCell<HashMap<(u32, DisplayId, u64, u64), u64>> =
        RefCell::new(HashMap::new());
    /// `take_turn` calls still running, by the same key as [`FAILED`]: a
    /// failure reaches only a call that can still read it.
    static WAITING: RefCell<HashSet<(u32, DisplayId, u64, u64)>> =
        RefCell::new(HashSet::new());
}

/// place_window for `window`, which another live session has (rules 8,
/// 10): a place in line, kept while the call waits. The window comes when
/// the holder is done with it, marks it free or stops using it, and the
/// mover takes it here. A timeout while still in line returns `window_pending`;
/// once the window moves here, the call waits for the outcome, up to
/// [`window_turn::DELIVERY_GRACE_MS`] past the timeout.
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
    let replaced_err = || {
        ControlError::failed(format!(
            "your request for the {app} window was withdrawn: you asked for another window"
        ))
    };
    let seconds = timeout.unwrap_or(120.0).clamp(0.0, 600.0);
    let initial = initial
        .or_else(|| core.read_with(cx, |c, _| c.displays.get(id).map(|d| (d.kind, d.lifetime))));
    let bundle = off(cx, move || crate::mac::app::bundle_id(target.pid)).await;
    let (wait_token, deadline_ms) = core.update(cx, |c, cx| {
        if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
            return Err(crate::control::agent::ended_during_lifetime_in(
                c, id, initial,
            ));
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
        let until = now + (seconds * 1000.0) as u64;
        c.displays.turns.set_call_until(w, id, tok, until);
        cx.notify();
        Ok((tok, until))
    })?;
    if let Some((_, lt)) = initial {
        WAITING.with(|m| m.borrow_mut().insert((w, id, lt, wait_token)));
        if let Some(seq) = request_seq {
            WAIT_SEQ.with(|m| m.borrow_mut().insert((w, id, lt, wait_token), seq));
        }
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
        let (verdict, live, known, protected, moving_to_us, superseded) =
            core.read_with(cx, |c, _| {
                let slot = c.displays.turns.slot(w);
                let verdict =
                    c.displays
                        .turns
                        .wait_verdict(w, id, wait_token, c.elapsed_ms(), deadline_ms);
                let live = initial
                    .is_some_and(|(_, lifetime)| c.displays.is_same_live_display(id, lifetime));
                let protected = c.autonomy.protected(bundle.as_deref());
                // Per call: a newer call by this display owns a move to it.
                let moving_to_us = slot.is_some_and(|s| {
                    s.moving && s.moving_to == Some(id) && s.moving_call() == Some(wait_token)
                });
                let superseded =
                    request_seq.is_some_and(|seq| !c.is_current_window_request(id, seq));
                (
                    verdict,
                    live,
                    slot.is_some(),
                    protected,
                    moving_to_us,
                    superseded,
                )
            });
        if !live {
            break Err(crate::control::agent::ended_during_lifetime(
                core, id, initial, cx,
            ));
        }
        if verdict == window_turn::Wait::Replaced {
            break Err(replaced_err());
        }
        if verdict == window_turn::Wait::Arrived {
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
        if verdict == window_turn::Wait::Stuck {
            break Err(ControlError::with_code(
                "window_pending",
                format!(
                    "the {app} window started moving to this display but has not arrived {} s past timeout_seconds. The move may still finish or roll back. Wait a few seconds, then call list_windows to see which display has it; don't act on the window until it is listed on this display",
                    window_turn::DELIVERY_GRACE_MS / 1000
                ),
            ));
        }
        if verdict == window_turn::Wait::Pending {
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
        // No lookup while the window moves: between displays it can read as
        // gone, and forgetting its slot would break the mover's rollback.
        if looked.elapsed() >= Duration::from_secs(2)
            && let Some(look) = core.read_with(cx, |c, _| c.displays.turns.look_start(w))
        {
            // A stalled lookup never holds the call past its timeout: its
            // result is dropped and the loop checks the turn again.
            let left = deadline_ms.saturating_sub(core.read_with(cx, |c, _| c.elapsed_ms()));
            let ex = cx.background_executor().clone();
            let lookup = ex.spawn(async move { windows::find(w).is_none() });
            let Some(gone) = within(lookup, ex.timer(Duration::from_millis(left))).await else {
                looked = Instant::now();
                continue;
            };
            if !same_live(cx) {
                break Err(crate::control::agent::ended_during_lifetime(
                    core, id, initial, cx,
                ));
            }
            // A move that started or ended during the lookup makes it stale.
            if gone && core.update(cx, |c, _| c.displays.turns.forget_unseen(w, look)) {
                break Err(ControlError::not_found(format!(
                    "the {app} window closed while you waited for it"
                )));
            }
            looked = Instant::now();
            continue;
        }
        cx.background_executor().timer(TICK).await;
    };
    core.update(cx, |c, cx| {
        if initial.is_some_and(|(_, lt)| c.displays.get(id).is_some_and(|d| d.lifetime == lt)) {
            let now = c.elapsed_ms();
            if c.displays.turns.call_returned(w, id, wait_token, now) {
                reconcile_ended_handovers(c, cx);
                cx.notify();
            }
        }
    });
    if let Some((_, lt)) = initial {
        FAILED.with(|f| f.borrow_mut().remove(&(w, id, lt, wait_token)));
        WAIT_SEQ.with(|m| m.borrow_mut().remove(&(w, id, lt, wait_token)));
        WAITING.with(|m| m.borrow_mut().remove(&(w, id, lt, wait_token)));
    }
    outcome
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
    let moved = match inputs_done(core, held.display, w, cx).await {
        Ok(()) => {
            crate::control::agent::transfer_window(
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
                if c.displays.turns.call_returned(w, id, wait_token, now) {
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
            let (to_initial, expected_slot_id, expected_waiter_token, waiting_call) = core
                .read_with(cx, |c, _| {
                    (
                        c.displays.get(to).map(|d| (d.kind, d.lifetime)),
                        c.displays.turns.slot_id(window),
                        c.displays.turns.waiter_token(window, to),
                        c.displays.turns.waiting_call(window, to, c.elapsed_ms()),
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
                    }
                    // The call waiting for this move hears why it failed. A
                    // return from a visit answers only a call that was in
                    // flight when the move started.
                    let call = if back {
                        waiting_call
                    } else {
                        expected_waiter_token
                    };
                    if let Some((_, lt)) = to_initial
                        && let Some(tok) = call
                        && same_to
                    {
                        let now = c.elapsed_ms();
                        publish_failed(
                            &mut c.displays.turns,
                            window,
                            to,
                            lt,
                            tok,
                            now,
                            code,
                            message,
                        );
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

/// `work`'s result, or `None` when `limit` ends first.
async fn within<T>(
    work: impl std::future::Future<Output = T>,
    limit: impl std::future::Future<Output = ()>,
) -> Option<T> {
    futures::pin_mut!(work, limit);
    match futures::future::select(work, limit).await {
        futures::future::Either::Left((value, _)) => Some(value),
        futures::future::Either::Right(_) => None,
    }
}

/// Tell display `to`'s call with token `tok` that the move of `window` to
/// it failed, if that call still runs: `take_turn` reports the failure
/// instead of `window_pending`. A call that already returned hears nothing,
/// and its place keeps the time it ended.
#[expect(
    clippy::too_many_arguments,
    reason = "keys the failure by window, waiter, display lifetime and call token"
)]
fn publish_failed(
    turns: &mut window_turn::Turns,
    window: u32,
    to: DisplayId,
    lifetime: u64,
    tok: u64,
    now_ms: u64,
    code: &str,
    message: String,
) -> bool {
    let key = (window, to, lifetime, tok);
    if !WAITING.with(|m| m.borrow().contains(&key))
        || !turns.leave_call_token(window, to, tok, now_ms)
    {
        return false;
    }
    let failed = if code == PROTECTED {
        Failed::Protected(message)
    } else {
        Failed::Error(message)
    };
    FAILED.with(|f| f.borrow_mut().insert(key, failed));
    true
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
    crate::control::agent::transfer_window_with_seq(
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A lookup that stalls past the timeout gives way; one that answers
    /// in time counts.
    #[test]
    fn a_stalled_lookup_gives_way_to_the_timeout() {
        use futures::executor::block_on;
        use futures::future::{pending, ready};
        assert_eq!(block_on(within(pending::<bool>(), ready(()))), None);
        assert_eq!(block_on(within(ready(true), pending::<()>())), Some(true));
    }

    /// A return from a short visit to display 7, whose call waits for it,
    /// fails: that call hears the failure. Once the call has returned, the
    /// same failure reaches nobody and leaves its place alone.
    #[test]
    fn a_failed_return_answers_only_a_running_call() {
        let mut turns = window_turn::Turns::default();
        turns.ensure_slot(123, 9, 30, "WeCom");
        let call = turns.join(123, 9, 30, "WeCom", 7, 0);
        let key = (123, 7, 1, call);
        WAITING.with(|m| m.borrow_mut().insert(key));
        assert!(publish_failed(
            &mut turns,
            123,
            7,
            1,
            call,
            2_000,
            "failed",
            "it kept going back".into()
        ));
        let heard = FAILED.with(|f| f.borrow_mut().remove(&key));
        assert!(matches!(heard, Some(Failed::Error(m)) if m == "it kept going back"));
        assert_eq!(turns.waiting_call(123, 7, 2_000), None);

        // The call returns at 2 s: a late failure with its own token.
        WAITING.with(|m| m.borrow_mut().remove(&key));
        assert!(turns.call_returned(123, 7, call, 2_000));
        let place = |t: &window_turn::Turns| {
            t.slot(123)
                .and_then(|s| s.waiters.iter().find(|w| w.display == 7))
                .map(|w| w.last_call_ms)
        };
        assert_eq!(place(&turns), Some(2_000));
        assert!(!publish_failed(
            &mut turns,
            123,
            7,
            1,
            call,
            9_000,
            PROTECTED,
            "late".into()
        ));
        assert!(FAILED.with(|f| f.borrow().get(&key).is_none()));
        assert_eq!(place(&turns), Some(2_000));
    }
}
