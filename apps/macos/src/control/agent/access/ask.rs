//! Makes a Window Request and interprets its answer.

use super::super::displays::lifetime::{ended_during_lifetime, ended_during_lifetime_in};
use super::current_window::{Now, where_now, window_autonomy_state};
use super::handover::hand_over;
use super::mode_grant::after_mode_grant;
use super::request::{card_note, transit_in_use};
use super::transfer::transfer_window_with_seq;
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::{app, windows};
use crate::model::{DisplayId, WindowTarget};
use agent_screen_model::access::Authority;
use agent_screen_model::held::Held;
use agent_screen_model::request::{NamedWindow, Resolution};
use agent_screen_model::{autonomy, held, window_turn};
use futures::FutureExt;
use gpui::{AsyncApp, Entity};
use serde_json::{Map, Value};
use std::time::{Duration, Instant};

/// How one Window Request ended for the asker.
pub(in crate::control::agent) enum Asked {
    Done(Map<String, Value>),
    /// The user said Hand Over, but another holder has the window now: ask
    /// again, naming it.
    Again(Held),
    /// User switched Ask -> Auto while the requested User Window is In Use:
    /// hand off to `wait_for_window` with the remaining timeout (#414).
    WaitInAuto {
        remaining: f64,
    },
    /// Autonomy Mode reverted (e.g. rapid Ask -> YOLO -> Ask) after the card
    /// withdrew for mode execution: put the card back up cleanly instead of
    /// dropping the request (#414).
    Reask {
        held: Option<Held>,
        why: Option<crate::autonomy::CardNote>,
    },
    /// Turning on `No restrictions` lifted Protected App gating on a live
    /// holder's window: hand off to Window Turn (`take_turn`) (#414).
    TakeTurn {
        remaining: f64,
    },
}

/// After the user's Hand Over: move the window from where it is now. The
/// holder the card named still has it: a Placement from there. The holder
/// let it go, as when its display ended and sent a Handover home: it is the
/// user's again, and goes over as their Handover, keeping its return
/// location. Another holder has it: ask again.
#[expect(
    clippy::too_many_arguments,
    reason = "handover follow-up threads display, session, window, and card context"
)]
async fn after_hand_over(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    target: WindowTarget,
    app: &str,
    named: Option<&Held>,
    seq: u64,
    cx: &mut AsyncApp,
) -> Result<Asked, ControlError> {
    let same_live = |cx: &AsyncApp| {
        core.read_with(cx, |c, _| {
            initial.is_some_and(|(_, lifetime)| c.displays.is_same_live_display(id, lifetime))
        })
    };
    let still_current =
        |cx: &AsyncApp| core.read_with(cx, |c, _| c.is_current_window_request(id, seq));
    let replaced_err = || {
        ControlError::failed(format!(
            "your request for the {app} window was withdrawn: you asked for another window"
        ))
    };
    if !still_current(cx) {
        return Err(replaced_err());
    }
    let state = match where_now(core, id, target, cx).await {
        Now::Here => held::NowState::Here,
        Now::Held(now) => held::NowState::Held(now),
        Now::Users(window) => held::NowState::Users(window),
        Now::Unheld => held::NowState::Unheld,
        Now::Gone => held::NowState::Gone,
    };
    if !same_live(cx) {
        return Err(ended_during_lifetime(core, id, initial, cx));
    }
    if !still_current(cx) {
        return Err(replaced_err());
    }
    let result = match held::decide_after_hand_over(state, named) {
        held::HandOverAction::AlreadyHere => Ok(Asked::Done(Map::new())),
        held::HandOverAction::Transfer(now) => transfer_window_with_seq(
            core,
            now.display,
            &now.label,
            id,
            initial,
            target,
            app,
            window_turn::Why::User,
            None,
            Some(seq),
            cx,
        )
        .await
        .map(Asked::Done),
        held::HandOverAction::AskAgain(now) => Ok(Asked::Again(now)),
        held::HandOverAction::FromUser(window) => hand_over(
            core,
            id,
            initial,
            window,
            Authority::User,
            None,
            Some(seq),
            cx,
        )
        .await
        .map(Asked::Done),
        held::HandOverAction::MovedUnheld => Err(ControlError::failed(format!(
            "the {app} window moved to another display while the user decided, so nothing moved. Call list_windows on your displays, then place_window again"
        ))),
        held::HandOverAction::Closed => Err(ControlError::failed(format!(
            "the {app} window closed while the user decided"
        ))),
    };
    if !same_live(cx) {
        return Err(ended_during_lifetime(core, id, initial, cx));
    }
    result
}

/// One Window Request, and what came of the user's answer.
#[expect(
    clippy::too_many_arguments,
    reason = "window approval prompt threads display, session, window, and card inputs"
)]
pub(in crate::control::agent) async fn ask_window(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    window: windows::Window,
    held: Option<Held>,
    seq: u64,
    timeout: Option<f64>,
    cx: &mut AsyncApp,
) -> Result<Asked, ControlError> {
    let target = window.target;
    let app = window.app.clone();
    let named = NamedWindow {
        target,
        app: window.app,
        title: window.title,
    };
    let initial = initial
        .or_else(|| core.read_with(cx, |c, _| c.displays.get(id).map(|d| (d.kind, d.lifetime))));
    let seconds = timeout.unwrap_or(120.0).clamp(1.0, 600.0);
    let until = Instant::now() + Duration::from_secs_f64(seconds);
    let review_held = held
        .as_ref()
        .is_some_and(|h| h.place == held::Place::Review);
    let live_held = held.is_some() && !review_held;
    let crossing = if review_held {
        autonomy::Crossing::ReviewWindow
    } else {
        autonomy::Crossing::UserWindow
    };
    let check_activity = held.is_none();
    let (init_bundle, init_hands, init_in_use, init_pressed) = off(cx, move || {
        let bundle = app::bundle_id(target.pid);
        let hands = crate::mac::activity::hands();
        let (in_use, pressed) = if check_activity {
            (
                crate::mac::activity::in_use(target.window_id),
                crate::mac::activity::pressed_on(target.window_id),
            )
        } else {
            (false, false)
        };
        (bundle, hands, in_use, pressed)
    })
    .await;
    enum Open {
        TakeTurn,
        Go,
        WaitInAuto,
        Card(
            agent_screen_model::request::RequestId,
            futures::channel::oneshot::Receiver<Resolution>,
            futures::channel::oneshot::Receiver<()>,
            bool,
        ),
    }
    let opened = core.update(cx, |c, cx| {
        if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
            return Err(ended_during_lifetime_in(c, id, initial));
        }
        if !c.is_current_window_request(id, seq) {
            return Err(ControlError::failed(format!(
                "your request for the {app} window was withdrawn: you asked for another window"
            )));
        }
        let mut watch_unlock = false;
        if live_held {
            if !c.autonomy.protected(init_bundle.as_deref()) {
                // `No restrictions` turned back on before the card opened: go
                // straight to Window Turn instead of leaving an unnecessary card
                // open (#414).
                c.window_notes.remove(&id);
                cx.notify();
                return Ok(Open::TakeTurn);
            }
            // Refresh the asking reason when a card names a protected live
            // holder (e.g. after `Asked::Again` switches holders) (#414).
            c.window_notes
                .insert(id, crate::autonomy::CardNote::Protected(app.clone()));
        } else {
            let live_mode = crate::autonomy::mode();
            let mut live_hands = init_hands;
            live_hands.unrestricted = crate::autonomy::unrestricted();
            let subject = autonomy::Subject {
                protected: c.autonomy.protected(init_bundle.as_deref()),
                kept: c.autonomy.kept.contains(target.window_id),
                in_use: if check_activity {
                    transit_in_use(c, target.window_id).unwrap_or(init_in_use)
                } else {
                    false
                },
                pressed: init_pressed,
            };
            match autonomy::decide(live_mode, crossing, subject, &live_hands) {
                autonomy::Decision::Go => {
                    c.window_notes.remove(&id);
                    cx.notify();
                    return Ok(Open::Go);
                }
                autonomy::Decision::WaitWindow if held.is_none() => {
                    c.window_notes.remove(&id);
                    cx.notify();
                    return Ok(Open::WaitInAuto);
                }
                _ => {
                    let note = card_note(live_mode, crossing, subject, &live_hands, &app);
                    watch_unlock = note == Some(crate::autonomy::CardNote::ScreenLocked);
                    match note {
                        Some(n) => c.window_notes.insert(id, n),
                        None => c.window_notes.remove(&id),
                    };
                }
            }
        }
        let watch = c.watch_autonomy();
        let (request, answer) = c
            .displays
            .request_window(id, named, held.clone())
            .ok_or_else(|| ended_during_lifetime_in(c, id, initial))?;
        cx.notify();
        Ok(Open::Card(request, answer, watch, watch_unlock))
    })?;
    let (request, answer, mode_watch, mut watch_unlock) = match opened {
        Open::TakeTurn => {
            return Ok(Asked::TakeTurn {
                remaining: until
                    .saturating_duration_since(Instant::now())
                    .as_secs_f64()
                    .max(1.0),
            });
        }
        Open::Go => {
            return after_mode_grant(core, id, initial, target, &app, seq, until, cx).await;
        }
        Open::WaitInAuto => {
            return Ok(Asked::WaitInAuto {
                remaining: until
                    .saturating_duration_since(Instant::now())
                    .as_secs_f64()
                    .max(1.0),
            });
        }
        Open::Card(request, answer, mode_watch, watch_unlock) => {
            (request, answer, mode_watch, watch_unlock)
        }
    };
    let mut answer = answer.fuse();
    let mut mode_watch = mode_watch.fuse();
    let mut mode_watch_closed = false;
    let resolution = loop {
        enum WaitEvent {
            Answered(Resolution),
            ModeChanged(bool),
            PollUnlock,
            Timeout,
        }
        let now = Instant::now();
        let poll_due = watch_unlock.then(|| {
            now + Duration::from_millis(agent_screen_model::user_activity::WAITING_SAMPLE_MS)
        });
        let is_poll = poll_due.is_some_and(|p| p < until);
        let next_wake = if is_poll {
            poll_due.expect("checked")
        } else {
            until
        };
        let timer = cx
            .background_executor()
            .timer(next_wake.saturating_duration_since(now));
        let event = if mode_watch_closed {
            futures::select_biased! {
                res = answer => WaitEvent::Answered(res.unwrap_or(Resolution::Ended)),
                _ = FutureExt::fuse(timer) => if is_poll { WaitEvent::PollUnlock } else { WaitEvent::Timeout },
            }
        } else {
            futures::select_biased! {
                res = answer => WaitEvent::Answered(res.unwrap_or(Resolution::Ended)),
                woken = mode_watch => WaitEvent::ModeChanged(woken.is_ok()),
                _ = FutureExt::fuse(timer) => if is_poll { WaitEvent::PollUnlock } else { WaitEvent::Timeout },
            }
        };
        match event {
            WaitEvent::Answered(res) => break res,
            WaitEvent::Timeout => {
                let timed_out = core.update(cx, |c, cx| {
                    let timed_out = initial.is_some_and(|(_, lifetime)| {
                        c.displays
                            .time_out_window_in_lifetime(id, lifetime, request)
                    });
                    if timed_out {
                        cx.notify();
                    }
                    timed_out
                });
                // An answer that came with the timer stands.
                if timed_out {
                    break Resolution::TimedOut;
                }
                break answer.await.unwrap_or(Resolution::Ended);
            }
            WaitEvent::ModeChanged(false) => {
                mode_watch_closed = true;
            }
            WaitEvent::ModeChanged(true) | WaitEvent::PollUnlock => {
                if matches!(event, WaitEvent::ModeChanged(true)) {
                    // Re-arm before awaiting off-thread reads so back-to-back
                    // toggles are never missed.
                    mode_watch = core.update(cx, |c, _| c.watch_autonomy()).fuse();
                }
                let check_activity = held.is_none();
                let (bundle, hands, in_use, pressed) = off(cx, move || {
                    let bundle = app::bundle_id(target.pid);
                    let hands = crate::mac::activity::hands();
                    let (in_use, pressed) = if check_activity {
                        (
                            crate::mac::activity::in_use(target.window_id),
                            crate::mac::activity::pressed_on(target.window_id),
                        )
                    } else {
                        (false, false)
                    };
                    (bundle, hands, in_use, pressed)
                })
                .await;
                if live_held {
                    // A Protected App card naming a live holder becomes
                    // eligible for Window Turn as soon as `No restrictions`
                    // turns on (#414).
                    let withdrew = core.update(cx, |c, cx| {
                        if c.autonomy.protected(bundle.as_deref()) {
                            return false;
                        }
                        let ok = initial.is_some_and(|(_, lt)| {
                            c.displays.withdraw_window_in_lifetime(id, lt, request)
                        });
                        if ok {
                            c.window_notes.remove(&id);
                            cx.notify();
                        }
                        ok
                    });
                    if withdrew {
                        let remaining = until
                            .saturating_duration_since(Instant::now())
                            .as_secs_f64()
                            .max(1.0);
                        return Ok(Asked::TakeTurn { remaining });
                    }
                    continue;
                }
                // Re-evaluate mode and `unrestricted` synchronously in the
                // same update that withdraws the card, so rapid toggles
                // (e.g. Ask -> YOLO -> Ask during the background read) never
                // withdraw the card under stale authority (#414).
                enum WakeAction {
                    Go,
                    WaitInAuto,
                    KeepCard(bool),
                }
                let action = core.update(cx, |c, cx| {
                    let live_mode = crate::autonomy::mode();
                    let mut live_hands = hands;
                    live_hands.unrestricted = crate::autonomy::unrestricted();
                    let subject = autonomy::Subject {
                        protected: c.autonomy.protected(bundle.as_deref()),
                        kept: c.autonomy.kept.contains(target.window_id),
                        in_use: if check_activity {
                            transit_in_use(c, target.window_id).unwrap_or(in_use)
                        } else {
                            false
                        },
                        pressed,
                    };
                    let decision = autonomy::decide(live_mode, crossing, subject, &live_hands);
                    if decision == autonomy::Decision::Go {
                        let withdrew = initial.is_some_and(|(_, lt)| {
                            c.displays.withdraw_window_in_lifetime(id, lt, request)
                        });
                        if withdrew {
                            c.window_notes.remove(&id);
                            cx.notify();
                            return WakeAction::Go;
                        }
                        return WakeAction::KeepCard(false);
                    }
                    if decision == autonomy::Decision::WaitWindow && held.is_none() {
                        let withdrew = initial.is_some_and(|(_, lt)| {
                            c.displays.withdraw_window_in_lifetime(id, lt, request)
                        });
                        if withdrew {
                            c.window_notes.remove(&id);
                            cx.notify();
                            return WakeAction::WaitInAuto;
                        }
                        return WakeAction::KeepCard(false);
                    }
                    let note = card_note(live_mode, crossing, subject, &live_hands, &app);
                    let still_locked = note == Some(crate::autonomy::CardNote::ScreenLocked);
                    let still_ours = initial.is_some_and(|(_, lt)| {
                        c.displays.get(id).is_some_and(|d| {
                            d.lifetime == lt
                                && d.requests
                                    .get(agent_screen_model::request::Kind::Window)
                                    .map(|r| r.id)
                                    == Some(request)
                        })
                    });
                    if still_ours {
                        match note {
                            Some(n) => c.window_notes.insert(id, n),
                            None => c.window_notes.remove(&id),
                        };
                        cx.notify();
                    }
                    WakeAction::KeepCard(still_ours && still_locked)
                });
                match action {
                    WakeAction::Go => {
                        return after_mode_grant(core, id, initial, target, &app, seq, until, cx)
                            .await;
                    }
                    WakeAction::WaitInAuto => {
                        let remaining = until
                            .saturating_duration_since(Instant::now())
                            .as_secs_f64()
                            .max(1.0);
                        return Ok(Asked::WaitInAuto { remaining });
                    }
                    WakeAction::KeepCard(still_locked) => {
                        watch_unlock = still_locked;
                    }
                }
            }
        }
    };
    match (resolution, &held) {
        (Resolution::HandedOver(_), Some(held)) => {
            return after_hand_over(core, id, initial, target, &app, Some(held), seq, cx).await;
        }
        // The user's window, which another session took while they decided.
        (Resolution::Claimed, _) => {
            return after_hand_over(core, id, initial, target, &app, None, seq, cx).await;
        }
        (Resolution::HandedOver(_), None) => {}
        (Resolution::Declined, Some(held)) => {
            // A Review Display's window is the user's to keep: no mode
            // takes it on a repeat (ADR 0025). `Core::answer` also records
            // Keep synchronously; guard this fallback with `seq` (#414).
            if held.place == held::Place::Review {
                core.update(cx, |c, _| {
                    if c.is_current_window_request(id, seq) {
                        c.autonomy.keep(target.window_id);
                    }
                });
            }
            return Err(ControlError::failed(held::declined_message(&app, held)));
        }
        (Resolution::Declined, None) => {
            // Keep: no Autonomy Mode takes it again (ADR 0025).
            core.update(cx, |c, _| {
                if c.is_current_window_request(id, seq) {
                    c.autonomy.keep(target.window_id);
                }
            });
            return Err(ControlError::failed(format!(
                "the user declined to hand over the {app} window; it stays theirs. Work without it, or launch the app yourself with launch_app"
            )));
        }
        (Resolution::TimedOut, _) => {
            let (mode, subject, hands) =
                window_autonomy_state(core, target, held.is_none(), cx).await;
            let reason =
                if held.is_some() && !review_held && subject.protected && !hands.unrestricted {
                    Some(autonomy::AskReason::ProtectedApp)
                } else {
                    autonomy::ask_reason(mode, crossing, subject, &hands)
                };
            return Err(ControlError::failed(held::timed_out_message_with(
                &app,
                seconds,
                held.as_ref(),
                mode,
                reason,
            )));
        }
        (Resolution::Replaced, _) => {
            return Err(ControlError::failed(format!(
                "your request for the {app} window was withdrawn: you asked for another window"
            )));
        }
        _ => {
            return Err(ended_during_lifetime(core, id, initial, cx));
        }
    }
    // The Handover moves it off the main thread; wait until it is there.
    let same_live = |cx: &AsyncApp| {
        core.read_with(cx, |c, _| {
            initial.is_some_and(|(_, lifetime)| c.displays.is_same_live_display(id, lifetime))
        })
    };
    for _ in 0..30 {
        if !same_live(cx) {
            return Err(ended_during_lifetime(core, id, initial, cx));
        }
        if core.read_with(cx, |c, _| c.displays.owned_elsewhere(id, target)) {
            return Err(ControlError::failed(format!(
                "another session took the {app} window before the handover completed; call place_window again to request it from that session"
            )));
        }
        let there = off(cx, move || {
            windows::on_display(id).iter().any(|w| w.target == target)
        })
        .await;
        if !same_live(cx) {
            return Err(ended_during_lifetime(core, id, initial, cx));
        }
        if there {
            return Ok(Asked::Done(Map::from_iter([(
                "handedOver".into(),
                Value::Bool(true),
            )])));
        }
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;
    }
    if !same_live(cx) {
        return Err(ended_during_lifetime(core, id, initial, cx));
    }
    Err(ControlError::failed(format!(
        "the user handed over the {app} window, but it didn't reach the display"
    )))
}
