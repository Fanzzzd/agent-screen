use super::{
    AsyncApp, ControlError, Core, DisplayId, Entity, Intent, Map, Value, json, off,
    reconcile_ended_handovers, settle, window_turn, windows,
};
use crate::model::WindowTarget;
use agent_screen_model::held::Held;
use agent_screen_model::window_turn::{Next, Turn, Why};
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
    if let (Some((_, lt)), Some(seq)) = (initial, request_seq) {
        WAIT_SEQ.with(|m| m.borrow_mut().insert((w, id, lt, wait_token), seq));
    }
    log::info!(
        "display {id}: in line for window {w} ({app}), which display {} has",
        held.display
    );
    ensure_mover(core, cx);
    let mut looked = Instant::now();
    let outcome = loop {
        let Standing {
            arrived,
            live,
            known,
            protected,
            moving_to_us,
            superseded,
            moved_to,
        } = core.read_with(cx, |c, _| {
            Standing::read(
                c,
                id,
                (w, wait_token),
                initial,
                bundle.as_deref(),
                request_seq,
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
            break Err(withdrawn_error(&app));
        }
        // Another display of this session asked for the window: the place
        // in line is that display's now, and the window goes there (#500).
        if let Some(to) = moved_to
            && !moving_to_us
        {
            break Err(replaced_by_error(&app, w, to));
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
            if let Some(error) = lost_window(core, id, initial, w, &app, cx).await {
                break Err(error);
            }
        }
        if Instant::now() >= until {
            break Err(timeout_error(core, id, initial, (w, wait_token), &app, cx));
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
    let gone = off(cx, move || windows::find(w).is_none()).await;
    let live = core.read_with(cx, |c, _| {
        initial.is_some_and(|(_, lifetime)| c.displays.is_same_live_display(id, lifetime))
    });
    if !live {
        return Some(crate::control::agent::ended_during_lifetime(
            core, id, initial, cx,
        ));
    }
    if !gone || !core.update(cx, |c, _| c.displays.turns.forget_unseen(w, look)) {
        return None;
    }
    Some(ControlError::not_found(format!(
        "the {app} window closed while you waited for it"
    )))
}

/// Where a waiting display stands in line for window `w`.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is one fact the wait loop reads about the window in one step"
)]
struct Standing {
    /// The display holds the window and none is moving it.
    arrived: bool,
    /// The display is the one that started the wait, and still live.
    live: bool,
    /// Some session still has the window.
    known: bool,
    protected: bool,
    moving_to_us: bool,
    /// The agent asked for another window since.
    superseded: bool,
    /// Another display of this session took the call's place in line (#500).
    moved_to: Option<DisplayId>,
}

impl Standing {
    fn read(
        c: &Core,
        id: DisplayId,
        (w, wait_token): (u32, u64),
        initial: Option<(crate::model::DisplayKind, u64)>,
        bundle: Option<&str>,
        request_seq: Option<u64>,
    ) -> Self {
        let slot = c.displays.turns.slot(w);
        Self {
            arrived: slot.is_some_and(|s| s.holder == id && !s.moving),
            live: initial
                .is_some_and(|(_, lifetime)| c.displays.is_same_live_display(id, lifetime)),
            known: slot.is_some(),
            protected: c.autonomy.protected(bundle),
            moving_to_us: c.displays.turns.moving_to(w, id),
            superseded: request_seq.is_some_and(|seq| !c.is_current_window_request(id, seq)),
            moved_to: c.displays.turns.replaced_by(w, wait_token),
        }
    }
}

fn withdrawn_error(app: &str) -> ControlError {
    ControlError::failed(format!(
        "your request for the {app} window was withdrawn: you asked for another window"
    ))
}

/// Another display of this session took the call's place (#500).
fn replaced_by_error(app: &str, w: u32, to: DisplayId) -> ControlError {
    ControlError::failed(format!(
        "your session asked for the {app} window (window_id {w}) again from display {to}, which took this call's place in line. The window goes to display {to}, not here, when that call gets it. To have it here instead, call place_window on this display again"
    ))
}

/// The answer at the call's queue timeout: the display ended, another
/// display of the session took its place, or the window is still pending.
fn timeout_error(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    (w, wait_token): (u32, u64),
    app: &str,
    cx: &mut AsyncApp,
) -> ControlError {
    let live = core.read_with(cx, |c, _| {
        initial.is_some_and(|(_, lifetime)| c.displays.is_same_live_display(id, lifetime))
    });
    if !live {
        return crate::control::agent::ended_during_lifetime(core, id, initial, cx);
    }
    // A replacement during the last window check still answers as one
    // (#500), not as a timeout.
    if let Some(to) = core.read_with(cx, |c, _| {
        (!c.displays.turns.moving_to(w, id))
            .then(|| c.displays.turns.replaced_by(w, wait_token))
            .flatten()
    }) {
        return replaced_by_error(app, w, to);
    }
    pending_error(core, id, w, app, cx)
}

fn pending_error(
    core: &Entity<Core>,
    id: DisplayId,
    w: u32,
    app: &str,
    cx: &mut AsyncApp,
) -> ControlError {
    let message = core.update(cx, |c, _| {
        let now = c.elapsed_ms();
        timeout_message(&mut c.displays, app, w, id, now)
    });
    ControlError::with_code("window_pending", message)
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
        FAILED.with(|f| f.borrow_mut().remove(&(w, id, lt, wait_token)));
        WAIT_SEQ.with(|m| m.borrow_mut().remove(&(w, id, lt, wait_token)));
    }
}

/// The `window_pending` text display `id`'s call for window `w` answers at
/// its queue timeout, a hard limit. A window moving to the display, or
/// landed there during the call's last check, is arriving: the call
/// applies no frame, and the repeat by `window_id` does. The text carries
/// the turn news it reads for this session, any window's.
fn timeout_message<T>(
    displays: &mut agent_screen_model::model::Displays<T>,
    app: &str,
    w: u32,
    id: DisplayId,
    now_ms: u64,
) -> String {
    let mut message = if displays.turns.arriving(w, id) {
        format!(
            "the {app} window (window_id {w}) is moving to your display or has just arrived. In about 3 s, call place_window again with window_id {w} and your other arguments (display_id, x, y, width, height), not the app name: it returns once the window is yours and applies any x, y, width and height, or puts you back in line if the move failed"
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

    /// Display 7 holds `WeCom` and Notes; display 8 waits in line for `WeCom`.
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
        d.turn_transfer(7, 8, WECOM, "WeCom", 30).unwrap();
        let message = timeout_message(&mut d, "WeCom", 123, 8, 40);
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
    }

    /// `WeCom` lands on display 8 during the call's last check: the call
    /// still answers `window_pending`, so it applies no frame, and the
    /// repeat by the answer's `window_id` frames the window in place.
    /// A repeat by app name would not.
    #[test]
    fn a_window_landed_at_the_timeout_is_framed_by_the_repeat_by_id() {
        use agent_screen_model::placement::frame_in_place;
        let mut d = holder_and_asker();
        let moved = d.turn_transfer(7, 8, WECOM, "WeCom", 30).unwrap();
        assert!(d.turn_moved_if(123, 8, Why::Done, None, 40, moved.move_token, None));
        d.finish_transfer(&moved);
        let message = timeout_message(&mut d, "WeCom", 123, 8, 50);
        assert!(message.contains("has just arrived"), "{message}");
        let id = repeat_id(&message);
        // WeCom is on display 8 beside a window of its own.
        let here = [789, 123];
        assert_eq!(frame_in_place(Some(id), here), Some(123));
        assert_eq!(frame_in_place(None, here), None);
    }

    /// Still in line at the timeout: the usual `window_pending`, no `window_id`.
    #[test]
    fn a_call_in_line_at_the_timeout_gets_the_usual_answer() {
        let mut d = holder_and_asker();
        let message = timeout_message(&mut d, "WeCom", 123, 8, 40);
        assert!(message.contains("with another agent session"), "{message}");
        assert!(!message.contains("window_id"), "{message}");
    }
}
