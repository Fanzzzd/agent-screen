use super::{
    AsyncApp, ControlError, Core, DisplayId, Entity, Intent, Map, Value, json, off,
    reconcile_ended_handovers, settle, window_turn, windows,
};
use crate::model::WindowTarget;
use agent_screen_model::held::Held;
use agent_screen_model::window_turn::{AtTimeout, Next, Turn, Why};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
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
}

/// place_window for `window`, which another live session has (rules 8,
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
            break Err(crate::control::agent::ended_during_lifetime(
                core, id, initial, cx,
            ));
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
            let gone = off(cx, move || windows::find(w).is_none()).await;
            if !same_live(cx) {
                break Err(crate::control::agent::ended_during_lifetime(
                    core, id, initial, cx,
                ));
            }
            if gone {
                core.update(cx, |c, _| c.displays.turns.forget(w));
                break Err(ControlError::not_found(format!(
                    "the {app} window closed while you waited for it"
                )));
            }
            // The mover could have started or finished during the lookup:
            // check again, but past the deadline decide now from fresh
            // state, never via the protection fallback.
            looked = Instant::now();
            if Instant::now() < until {
                continue;
            }
        }
        if Instant::now() >= until {
            if !same_live(cx) {
                break Err(crate::control::agent::ended_during_lifetime(
                    core, id, initial, cx,
                ));
            }
            let answer = core.update(cx, |c, _| {
                let current = request_seq.is_none_or(|seq| c.is_current_window_request(id, seq));
                let now = c.elapsed_ms();
                timeout_answer(&mut c.displays, current, &app, w, id, now)
            });
            break match answer {
                Deadline::Replaced => Err(replaced_err()),
                Deadline::Arrived => Ok(Map::from_iter([("takenFrom".into(), json!(held.label))])),
                Deadline::Pending(message) => {
                    Err(ControlError::with_code("window_pending", message))
                }
            };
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

/// What a call for a window answers at its queue timeout.
#[derive(Debug, PartialEq, Eq)]
enum Deadline {
    /// A newer request from the same display replaced this call, so its
    /// frame must not be applied over the newer call's.
    Replaced,
    /// The window is here; the reply's turn news is left unread for
    /// `turn::attach`.
    Arrived,
    /// The `window_pending` text, with the turn news it read for this
    /// session, any window's.
    Pending(String),
}

/// What display `id`'s call for window `w` answers at its queue timeout.
/// `current` says the call is still the display's latest request.
fn timeout_answer<T>(
    displays: &mut agent_screen_model::model::Displays<T>,
    current: bool,
    app: &str,
    w: u32,
    id: DisplayId,
    now_ms: u64,
) -> Deadline {
    if !current {
        return Deadline::Replaced;
    }
    let at = displays.turns.at_timeout(w, id);
    if at == AtTimeout::Arrived {
        return Deadline::Arrived;
    }
    let entries = displays.turn_entries(id, Some(w), now_ms);
    Deadline::Pending(pending_message(app, w, at, &entries))
}

/// The `window_pending` text at the queue timeout, with the turn news
/// `turn_entries` just consumed for this session, any window's.
fn pending_message(app: &str, w: u32, at: AtTimeout, entries: &[window_turn::Entry]) -> String {
    let mut message = if at == AtTimeout::Arriving {
        format!(
            "the {app} window (window_id {w}) is being moved to your display now. In about 3 s, call place_window again with window_id {w} and your other arguments (display_id, x, y, width, height), not the app name: it returns once the window is yours and applies any x, y, width and height, or puts you back in line if the move failed"
        )
    } else {
        format!(
            "the {app} window is with another agent session, which is using it. It moves to you when that session is done with it, marks it free, or has not used it for 30 s. Repeat place_window, or do other work first. Nobody asks the user, so don't ask them to quit the app"
        )
    };
    if !entries.is_empty() {
        message.push('\n');
        message.push_str(&window_turn::line(entries));
    }
    message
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
    use agent_screen_model::model::{Displays, Origin, Owner};

    fn owner(key: &str, connection: u64) -> Owner {
        Owner {
            session_key: key.into(),
            client: "Codex".into(),
            title: key.into(),
            connection,
        }
    }

    /// Display 7 holds WeCom and Notes; display 8 waits in line for WeCom.
    fn holder_and_asker() -> Displays<()> {
        let mut d: Displays<()> = Displays::default();
        d.add(7, "d7".into(), (800.0, 600.0), Some(owner("holder", 1)), ());
        d.add(8, "d8".into(), (800.0, 600.0), Some(owner("asker", 2)), ());
        d.get_mut(7).unwrap().claim(WECOM, Origin::Launched, None);
        d.get_mut(7).unwrap().claim(NOTES, Origin::Launched, None);
        d.turn_join(123, 7, 30, "WeCom", 8, 0);
        // Notes moves to display 8: news display 8 has not read yet.
        let moved = d.turn_transfer(7, 8, NOTES, "Notes", 10).unwrap();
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

    /// The handoff lands during the call's last lookup: the success reply
    /// reads no news, so `turn::attach` gets WeCom's and Notes' news once.
    #[test]
    fn an_arrival_at_the_timeout_leaves_the_news_for_the_reply() {
        let mut d = holder_and_asker();
        let moved = d.turn_transfer(7, 8, WECOM, "WeCom", 30).unwrap();
        assert!(d.turn_moved_if(123, 8, Why::Done, None, 40, moved.move_token, None));
        d.finish_transfer(&moved);
        assert_eq!(
            timeout_answer(&mut d, true, "WeCom", 123, 8, 50),
            Deadline::Arrived
        );
        let heard = |d: &mut Displays<()>| {
            d.turn_entries(8, Some(123), 60)
                .into_iter()
                .filter(|e| e.ev.is_some())
                .map(|e| e.w)
                .collect::<Vec<_>>()
        };
        let mut first = heard(&mut d);
        first.sort_unstable();
        assert_eq!(first, vec![123, 456]);
        assert!(heard(&mut d).is_empty());
    }

    /// Display 8 asked for WeCom by app name and timed out while it was
    /// arriving: the answer names the window, says to repeat the call, and
    /// carries Notes' unread news.
    #[test]
    fn the_arriving_answer_keeps_the_window_id_and_other_windows_news() {
        let mut d = holder_and_asker();
        d.turn_transfer(7, 8, WECOM, "WeCom", 30).unwrap();
        let Deadline::Pending(message) = timeout_answer(&mut d, true, "WeCom", 123, 8, 40) else {
            panic!("not pending");
        };
        assert!(message.contains("window_id 123"), "{message}");
        assert!(
            message.contains("call place_window again with window_id 123"),
            "{message}"
        );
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
    }

    /// Display 8 asked for WeCom by app name and timed out while it was
    /// arriving. Once the handoff lands, the repeat with the answer's
    /// window_id takes just its new frame; a repeat by app name would not.
    #[test]
    fn a_repeat_by_the_answers_window_id_frames_the_arrived_window() {
        use agent_screen_model::placement::frame_in_place;
        let mut d = holder_and_asker();
        let moved = d.turn_transfer(7, 8, WECOM, "WeCom", 30).unwrap();
        let Deadline::Pending(message) = timeout_answer(&mut d, true, "WeCom", 123, 8, 40) else {
            panic!("not pending");
        };
        let id: i64 = message
            .split("call place_window again with window_id ")
            .nth(1)
            .and_then(|rest| rest.split(' ').next())
            .and_then(|n| n.parse().ok())
            .expect(&message);
        assert!(d.turn_moved_if(123, 8, Why::Done, None, 50, moved.move_token, None));
        d.finish_transfer(&moved);
        assert_eq!(d.turns.at_timeout(123, 8), AtTimeout::Arrived);
        // WeCom is now on display 8 beside a window of its own.
        let here = [789, 123];
        assert_eq!(frame_in_place(Some(id), here), Some(123));
        assert_eq!(frame_in_place(None, here), None);
    }

    /// Two calls from display 8 ask for WeCom with different frames; the
    /// second replaces the first. The handoff lands during the first call's
    /// last lookup: it answers replaced and leaves the news unread, and
    /// only the second call's frame is applied.
    #[test]
    fn a_replaced_call_at_the_timeout_applies_no_frame() {
        let mut d = holder_and_asker();
        let moved = d.turn_transfer(7, 8, WECOM, "WeCom", 30).unwrap();
        assert!(d.turn_moved_if(123, 8, Why::Done, None, 40, moved.move_token, None));
        d.finish_transfer(&moved);
        let calls = [
            (false, (0.0, 0.0, 400.0, 300.0)),
            (true, (50.0, 50.0, 900.0, 600.0)),
        ];
        let mut applied = Vec::new();
        for (current, frame) in calls {
            match timeout_answer(&mut d, current, "WeCom", 123, 8, 50) {
                Deadline::Arrived => applied.push(frame),
                Deadline::Replaced => assert!(!current),
                Deadline::Pending(m) => panic!("{m}"),
            }
        }
        assert_eq!(applied, vec![(50.0, 50.0, 900.0, 600.0)]);
        assert!(
            d.turn_entries(8, Some(123), 60)
                .iter()
                .any(|e| e.ev.is_some())
        );
    }
}
