//! Moves a window and its record between Agent Displays.

use super::super::displays::lifetime::ended_during_lifetime_in;
use super::super::input::release_hold_on;
use super::super::windows::place_lifecycle::{
    MoveAuth, ReopenCheck, guard_placed_with, held, place_and_hold_for_lifetime_with,
};
use super::super::windows::reopen::{begin_reopen_handover, forget_reopened, reopened_token};
use super::held::settle_ended_holder;
use super::request::same_lifetime_in;
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::{app, windows};
use crate::model::{DisplayId, Origin, WindowTarget};
use agent_screen_model::{autonomy, window_turn};
use gpui::{AsyncApp, Entity};
use serde_json::{Map, Value, json};

/// Move a window another session holds from display `from` onto display
/// `to`: on the user's answer or their words, or by Window Turn (ADR 0030).
/// The holder's records let it go; a Handover the user gave the holder
/// still returns to the user (ADR 0017). A window coming back from a visit
/// gets the record its session had. Both sessions hear it once in `turns`.
#[expect(
    clippy::too_many_arguments,
    reason = "window transfer threads source, destination, session, and display metadata"
)]
pub(in crate::control) async fn transfer_window(
    core: &Entity<Core>,
    from: DisplayId,
    label: &str,
    to: DisplayId,
    to_initial: Option<(crate::model::DisplayKind, u64)>,
    target: WindowTarget,
    app: &str,
    why: window_turn::Why,
    due: Option<window_turn::Next>,
    cx: &mut AsyncApp,
) -> Result<Map<String, Value>, ControlError> {
    transfer_window_with_seq(
        core, from, label, to, to_initial, target, app, why, due, None, cx,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "sequenced window transfer threads source, destination, session, and turn sequence"
)]
pub(in crate::control) async fn transfer_window_with_seq(
    core: &Entity<Core>,
    from: DisplayId,
    label: &str,
    to: DisplayId,
    to_initial: Option<(crate::model::DisplayKind, u64)>,
    target: WindowTarget,
    app: &str,
    why: window_turn::Why,
    due: Option<window_turn::Next>,
    request_seq: Option<u64>,
    cx: &mut AsyncApp,
) -> Result<Map<String, Value>, ControlError> {
    transfer_window_inner(
        core,
        from,
        label,
        to,
        to_initial,
        target,
        app,
        why,
        due,
        false,
        request_seq,
        cx,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "inner window transfer threads source, destination, session, and optional sequence"
)]
pub(in crate::control::agent) async fn transfer_window_inner(
    core: &Entity<Core>,
    from: DisplayId,
    label: &str,
    to: DisplayId,
    to_initial: Option<(crate::model::DisplayKind, u64)>,
    target: WindowTarget,
    app: &str,
    why: window_turn::Why,
    due: Option<window_turn::Next>,
    auto_review: bool,
    request_seq: Option<u64>,
    cx: &mut AsyncApp,
) -> Result<Map<String, Value>, ControlError> {
    let w = target.window_id;
    let to_initial = to_initial
        .or_else(|| core.read_with(cx, |c, _| c.displays.get(to).map(|d| (d.kind, d.lifetime))));
    let xfer = Xfer {
        core,
        from,
        label,
        to,
        to_initial,
        target,
        app,
        why,
        due,
        auto_review,
        request_seq,
        w,
    };
    let prep = xfer.prepare(cx).await?;
    let begun = core.update(cx, |c, cx| xfer.begin(c, cx, &prep))?;
    let handed_over = begun.moved.record.origin == Origin::HandedOver;
    let explicit_user_transfer = why == window_turn::Why::User && !auto_review;
    let _explicit_handover_guard = explicit_user_transfer.then(|| begin_reopen_handover(w));
    // Capture the reopen token ONCE before the transfer begins so retries and
    // the post-placement guard stay bound to this exact token and never lose
    // protection if an explicit Hand Over clears `REOPEN` meanwhile (#413).
    let captured_reopen_token = (!explicit_user_transfer)
        .then(|| reopened_token(target))
        .flatten();
    let transfer_reopen = match captured_reopen_token {
        Some(token) => ReopenCheck::TokenFrom {
            token,
            from,
            allow_from_source: true,
        },
        None => ReopenCheck::None,
    };
    let begun = match place_and_hold_for_lifetime_with(
        core,
        target,
        to,
        to_initial,
        prep.move_auth.clone(),
        begun.review_source,
        request_seq,
        Some(begun.moved.to_serial()),
        Some(begun.moved.serial()),
        transfer_reopen,
        cx,
    )
    .await
    {
        Ok(()) => begun,
        Err(e) => xfer.unwind(&e, begun, &prep, cx).await?,
    };
    let from_lifetime = begun.moved.from_lifetime;
    let (ended_err, kick_turn, release_from) = core.update(cx, |c, cx| xfer.commit(c, cx, begun));
    xfer.release_holder(from_lifetime, release_from, cx);
    if kick_turn {
        crate::control::turn::kick(core, cx);
    }
    if let Some(err) = ended_err {
        return Err(err);
    }
    xfer.stop_holders_input(from_lifetime, cx);
    log::info!(
        "window {w} ({app}) moved from display {from} ({label}) to display {to}, another session's ({})",
        why.as_str()
    );
    let guard_reopen_token = if explicit_user_transfer {
        forget_reopened(w);
        None
    } else {
        captured_reopen_token
    };
    guard_placed_with(
        core,
        target,
        to,
        prep.move_auth.map(MoveAuth::for_retry),
        request_seq,
        guard_reopen_token,
        cx,
    );
    let mut reply = Map::from_iter([("takenFrom".into(), json!(label))]);
    if handed_over {
        reply.insert("handedOver".into(), Value::Bool(true));
    }
    Ok(reply)
}

/// What stays fixed while a window moves between two displays.
struct Xfer<'a> {
    core: &'a Entity<Core>,
    from: DisplayId,
    label: &'a str,
    to: DisplayId,
    to_initial: Option<(crate::model::DisplayKind, u64)>,
    target: WindowTarget,
    app: &'a str,
    why: window_turn::Why,
    due: Option<window_turn::Next>,
    auto_review: bool,
    request_seq: Option<u64>,
    w: u32,
}

/// Whether a turn waiter is moving and, if so, the app's bundle id.
enum TurnBundle {
    None,
    Waiter(Option<String>),
}

/// What the move checks off-thread before it starts.
struct Prep {
    stranded_from_lt: Option<u64>,
    stranded_review: bool,
    auto_check: Option<(Option<String>, agent_screen_model::user_activity::Hands)>,
    turn_bundle: TurnBundle,
    move_auth: Option<MoveAuth>,
}

/// The records the move started with.
struct Begun {
    moved: agent_screen_model::held::Transfer,
    record: Option<crate::model::Record>,
    back: Option<crate::model::Record>,
    wait_token: Option<u64>,
    review_source: Option<(DisplayId, bool)>,
}

impl Xfer<'_> {
    /// A transfer that committed on an ended `to` already took the window
    /// from the holder: its held input goes with it.
    fn release_holder(&self, from_lifetime: u64, release_from: bool, cx: &mut AsyncApp) {
        let Self { core, from, w, .. } = *self;
        if release_from {
            release_hold_on(from, w);
            core.update(cx, |c, cx| {
                if c.displays
                    .get(from)
                    .is_some_and(|d| d.lifetime == from_lifetime)
                {
                    let _ = c.input_queue.window_given(from, w);
                    cx.notify();
                }
            });
        }
    }

    /// The window is the asker's now.
    fn stop_holders_input(&self, from_lifetime: u64, cx: &mut AsyncApp) {
        let Self { core, from, w, .. } = *self;
        // The window is the asker's now: the original holder's drag in it, held or
        // queued, stops, as it would act on the window on the asker's display.
        let from_same_lt = core.read_with(cx, |c, _| {
            c.displays
                .get(from)
                .is_some_and(|d| d.lifetime == from_lifetime)
        });
        if from_same_lt {
            release_hold_on(from, w);
            let stopped = core.update(cx, |c, cx| {
                let stopped = if c
                    .displays
                    .get(from)
                    .is_some_and(|d| d.lifetime == from_lifetime)
                {
                    c.input_queue.window_given(from, w)
                } else {
                    0
                };
                cx.notify();
                stopped
            });
            if stopped > 0 {
                log::info!(
                    "display {from}: {stopped} input request(s) on window {w} stopped, the window went to another session"
                );
            }
        }
    }

    /// The reads that come before the move: the holder's input ends, and
    /// the window's app and the user's hands are read.
    async fn prepare(&self, cx: &mut AsyncApp) -> Result<Prep, ControlError> {
        let Self {
            core,
            from,
            label,
            target,
            app,
            due,
            auto_review,
            w,
            ..
        } = *self;
        // A move on the user's word waits for the holder's input to end; the
        // mover's waits for nothing, and its pick is checked below.
        if due.is_none() {
            crate::control::turn::inputs_done(core, from, w, cx).await?;
        }
        // A Review Display may have a window still physically parked on it after
        // its return finished and failed/bounced back (#414). Never race an
        // active `return_handovers` / `send_home_from`, and verify pure physical
        // placement (ignoring `RECORDED_OWNERS`) off-thread.
        let (stranded_from_lt, actively_returning) = core.read_with(cx, |c, _| {
            let Some(d) = c
                .displays
                .get(from)
                .filter(|d| d.is_ended() && (d.returned.contains(&w) || !d.holds(target)))
            else {
                return (None, false);
            };
            if c.is_returning_handover(from, d.lifetime, w) {
                (None, true)
            } else {
                (Some(d.lifetime), false)
            }
        });
        if actively_returning {
            return Err(ControlError::failed(format!(
                "the {app} window is currently returning to the user from {label}; call place_window again in a moment"
            )));
        }
        let turn_waiter = matches!(due, Some(window_turn::Next::To(_, _)));
        let (stranded_review, auto_check, turn_bundle) =
            if stranded_from_lt.is_some() || auto_review || turn_waiter {
                let check_stranded = stranded_from_lt.is_some();
                off(cx, move || {
                    let stranded = check_stranded && windows::physically_on_display(from, target);
                    let bundle = (auto_review || turn_waiter).then(|| app::bundle_id(target.pid));
                    let auto = auto_review
                        .then(|| (bundle.clone().flatten(), crate::mac::activity::hands()));
                    let turn_b = if turn_waiter {
                        TurnBundle::Waiter(bundle.flatten())
                    } else {
                        TurnBundle::None
                    };
                    (stranded, auto, turn_b)
                })
                .await
            } else {
                (false, None, TurnBundle::None)
            };
        let move_auth = auto_check
            .as_ref()
            .map(|(b, _)| MoveAuth::Review(b.clone()))
            .or_else(|| match &turn_bundle {
                TurnBundle::Waiter(b) => Some(MoveAuth::TurnWaiter(b.clone())),
                TurnBundle::None => None,
            });
        Ok(Prep {
            stranded_from_lt,
            stranded_review,
            auto_check,
            turn_bundle,
            move_auth,
        })
    }

    /// Claim the window on the main thread: the records move in one step.
    fn begin(
        &self,
        c: &mut Core,
        cx: &mut gpui::Context<Core>,
        prep: &Prep,
    ) -> Result<Begun, ControlError> {
        let Self {
            from,
            to,
            to_initial,
            target,
            app,
            due,
            auto_review,
            request_seq,
            w,
            ..
        } = *self;
        let stranded_from_lt = prep.stranded_from_lt;
        let stranded_review = prep.stranded_review;
        let auto_check = &prep.auto_check;
        let turn_bundle = &prep.turn_bundle;
        if !to_initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(to, lt)) {
            return Err(ended_during_lifetime_in(c, to, to_initial));
        }
        if request_seq.is_some_and(|seq| !c.is_current_window_request(to, seq)) {
            return Err(ControlError::failed(format!(
                "your request for the {app} window was withdrawn: you asked for another window"
            )));
        }
        if let Some((bundle, hands)) = auto_check {
            let live_mode = crate::autonomy::mode();
            let mut live_hands = *hands;
            live_hands.unrestricted = crate::autonomy::unrestricted();
            let subject = autonomy::Subject {
                protected: c.autonomy.protected(bundle.as_deref()),
                kept: c.autonomy.kept.contains(w),
                ..autonomy::Subject::default()
            };
            if autonomy::decide(
                live_mode,
                autonomy::Crossing::ReviewWindow,
                subject,
                &live_hands,
            ) != autonomy::Decision::Go
            {
                return Err(ControlError::failed(format!(
                    "the {app} window wasn't moved: the Autonomy Mode or window protection changed. Call place_window again to ask for it"
                )));
            }
        }
        if let TurnBundle::Waiter(bundle) = turn_bundle
            && c.autonomy.protected(bundle.as_deref())
        {
            return Err(ControlError::with_code(
                crate::control::turn::PROTECTED,
                format!("the {app} window belongs to a Protected App"),
            ));
        }
        crate::control::turn::settle(c);
        let now = c.elapsed_ms();
        // In the same step as the move: no input of the holder's runs,
        // and the mover's pick still stands (rules 2, 20).
        if let Err(why_not) = c.displays.turn_still_due(w, from, due, now) {
            return Err(ControlError::with_code(
                crate::control::turn::NOT_DUE,
                format!("the {app} window did not move: {why_not}"),
            ));
        }
        cx.notify();
        let record = c
            .displays
            .get(from)
            .and_then(|d| d.records.get(&w).cloned());
        let back = c
            .displays
            .turns
            .slot(w)
            .and_then(|s| s.away.as_ref())
            .filter(|a| a.from == to)
            .and_then(|a| a.record.clone());
        let wait_token = c.displays.turns.waiter_token(w, to);
        let stranded = stranded_review
            && c.displays.get(from).is_some_and(|d| {
                Some(d.lifetime) == stranded_from_lt
                    && !c.is_returning_handover(from, d.lifetime, w)
            });
        let review_source = if stranded {
            Some((from, true))
        } else if auto_review {
            // Recorded Review windows moving under YOLO must also verify
            // physical presence on `from` inside the move lane so a window
            // that reached the user's screen after selection cannot bypass
            // user-window rules (#414).
            Some((from, false))
        } else {
            None
        };
        // Refused unless `from` holds the window (or it was confirmed
        // physically stranded on an ended Review Display with no active return
        // and no live holder); the turn starts only with the move.
        c.displays
            .turn_transfer_on_review(from, to, target, app, now, stranded)
            .map(|moved| Begun {
                moved,
                record,
                back,
                wait_token,
                review_source,
            })
            .map_err(ControlError::failed)
    }

    /// The placement failed with `e`: take the move back. `Ok` hands the
    /// records back when the window is on the display anyway.
    async fn unwind(
        &self,
        e: &str,
        begun: Begun,
        prep: &Prep,
        cx: &mut AsyncApp,
    ) -> Result<Begun, ControlError> {
        let Self {
            core,
            from,
            label,
            to,
            to_initial,
            target,
            app,
            w,
            ..
        } = *self;
        let same_lt_now = core.read_with(cx, |c, _| same_lifetime_in(c, to, to_initial));
        let physically_on_to =
            same_lt_now && off(cx, move || windows::physically_on_display(to, target)).await;
        if physically_on_to {
            // Window physically landed on `to` (e.g. `AXPosition` moved it before
            // `AXSize` was cancelled or settling exited): fall through to the
            // standard commit block so ownership and Window Turn visit return
            // state (`turn_moved_if`) both match physical placement (ADR 0030, #414).
            return Ok(begun);
        }
        let Begun {
            moved, wait_token, ..
        } = begun;
        let move_token = moved.move_token;
        let move_auth = &prep.move_auth;
        let still_on_from = !same_lt_now && held(target, from, cx).await;
        let (ended_err, became_protected, kick_turn) = core.update(cx, |c, cx| {
            let same_lt = same_lifetime_in(c, to, to_initial);
            let same_live =
                to_initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(to, lt));
            let same_move = move_token.is_none_or(|tok| c.displays.turns.is_moving_token(w, tok));
            let from_same_lt = c
                .displays
                .get(from)
                .is_some_and(|d| d.lifetime == moved.from_lifetime);
            let restored_from = same_move && (same_lt || still_on_from);
            if restored_from {
                c.displays.undo_transfer(moved);
            } else if same_lt {
                c.displays.finish_transfer(&moved);
            }
            if let Some(tok) = move_token {
                c.displays.turns.stop_moving(w, tok);
            }
            if same_move && !from_same_lt {
                c.displays.turns.forget(w);
            } else if same_move && same_lt {
                let now = c.elapsed_ms();
                if let Some(wtok) = wait_token {
                    let _ = c.displays.turns.leave_call_token(w, to, wtok, now);
                }
            }
            let kick_turn = if restored_from && from_same_lt {
                settle_ended_holder(c, from, w, false, cx)
            } else {
                false
            };
            cx.notify();
            let became_protected = matches!(
                move_auth,
                Some(MoveAuth::TurnWaiter(b)) if c.autonomy.protected(b.as_deref())
            );
            (
                (!same_live).then(|| ended_during_lifetime_in(c, to, to_initial)),
                became_protected,
                kick_turn,
            )
        });
        if kick_turn {
            crate::control::turn::kick(core, cx);
        }
        if let Some(err) = ended_err {
            return Err(err);
        }
        if became_protected {
            return Err(ControlError::with_code(
                crate::control::turn::PROTECTED,
                format!("the {app} window belongs to a Protected App"),
            ));
        }
        Err(ControlError::failed(format!(
            "the {app} window could not move from {label}: {e}"
        )))
    }

    /// The window is on `to`: record the move, or undo it if the display
    /// ended or a newer turn took the window meanwhile.
    fn commit(
        &self,
        c: &mut Core,
        cx: &mut gpui::Context<Core>,
        begun: Begun,
    ) -> (Option<ControlError>, bool, bool) {
        let Self {
            from,
            to,
            to_initial,
            app,
            why,
            w,
            ..
        } = *self;
        let Begun {
            moved,
            record,
            back,
            ..
        } = begun;
        let move_token = moved.move_token;
        let from_lifetime = moved.from_lifetime;
        let same_lt = same_lifetime_in(c, to, to_initial);
        let same_live = to_initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(to, lt));
        let same_move = move_token.is_none_or(|tok| c.displays.turns.is_moving_token(w, tok));
        if same_lt {
            // Always clear the pending transfer marker on the same display
            // lifetime (even if it entered Review Display) so later transfers
            // are never blocked by a stuck `handing_over` entry.
            c.displays.finish_transfer(&moved);
        }
        if !same_live {
            let from_same_lt = c
                .displays
                .get(from)
                .is_some_and(|d| d.lifetime == from_lifetime);
            let mut kick_turn = false;
            let mut committed = false;
            if same_move && same_lt {
                // The window physically landed on `to` before `to` ended during
                // settling: commit `turn_moved_if` onto `to` so its return
                // obligation (`away`) is preserved and the mover immediately
                // sends the visit back to `from` (ADR 0030, #414). If it was a
                // permanent Handover (`Stay`) skipped by `Core::end`'s initial
                // `return_handovers`, return it home now.
                if let Some(record) = back
                    && let Some(d) = c.displays.get_mut(to)
                {
                    d.records.insert(w, record);
                }
                let now = c.elapsed_ms();
                let _ = c.displays.turn_moved_if(
                    w,
                    to,
                    why,
                    record,
                    now,
                    move_token,
                    Some(from_lifetime),
                );
                committed = true;
                kick_turn = settle_ended_holder(c, to, w, true, cx);
            } else {
                if let Some(tok) = move_token {
                    c.displays.turns.stop_moving(w, tok);
                }
                if same_move && !from_same_lt {
                    c.displays.turns.forget(w);
                } else if same_move && from_same_lt {
                    c.displays.undo_transfer(moved);
                    kick_turn = settle_ended_holder(c, from, w, false, cx);
                }
            }
            cx.notify();
            return (
                Some(ended_during_lifetime_in(c, to, to_initial)),
                kick_turn,
                committed && from_same_lt,
            );
        }
        if !same_move {
            cx.notify();
            return (
                Some(ControlError::failed(format!(
                    "the {app} window was taken back or moved by a newer turn before the transfer completed"
                ))),
                false,
                false,
            );
        }
        if let Some(record) = back
            && let Some(d) = c.displays.get_mut(to)
        {
            d.records.insert(w, record);
        }
        let now = c.elapsed_ms();
        let _ = c
            .displays
            .turn_moved_if(w, to, why, record, now, move_token, Some(from_lifetime));
        cx.notify();
        (None, false, false)
    }
}
