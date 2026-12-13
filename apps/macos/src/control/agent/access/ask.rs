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

type Initial = Option<(crate::model::DisplayKind, u64)>;

/// A Window Request in progress: what stays fixed while its card is up.
struct Ask<'a> {
    core: &'a Entity<Core>,
    id: DisplayId,
    initial: Initial,
    target: WindowTarget,
    app: String,
    held: Option<Held>,
    seq: u64,
    seconds: f64,
    until: Instant,
    crossing: autonomy::Crossing,
    review_held: bool,
    live_held: bool,
}

/// The window's app and the user's hands, as one read off the main thread.
#[derive(Clone)]
struct Reading {
    bundle: Option<String>,
    hands: agent_screen_model::user_activity::Hands,
    in_use: bool,
    pressed: bool,
}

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

enum WaitEvent {
    Answered(Resolution),
    ModeChanged(bool),
    PollUnlock,
    Timeout,
}

/// What the card does after the mode or the user's activity changed.
enum Wake {
    /// The request ends here with this answer.
    Early(Asked),
    /// The card stays up; whether it still waits on the screen unlocking.
    Watch(bool),
    /// Nothing changed for the card.
    Unchanged,
}

/// How the wait on the card ended.
enum Waited {
    Resolved(Resolution),
    Early(Asked),
}

/// Re-evaluates mode and `unrestricted` in the same update that withdraws
/// the card.
enum WakeAction {
    Go,
    WaitInAuto,
    KeepCard(bool),
}

impl Ask<'_> {
    /// Seconds left of the request's own timeout, at least one.
    fn remaining(&self) -> f64 {
        self.until
            .saturating_duration_since(Instant::now())
            .as_secs_f64()
            .max(1.0)
    }

    fn same_live(&self, cx: &AsyncApp) -> bool {
        self.core.read_with(cx, |c, _| {
            self.initial
                .is_some_and(|(_, lifetime)| c.displays.is_same_live_display(self.id, lifetime))
        })
    }

    fn ended(&self, cx: &mut AsyncApp) -> ControlError {
        ended_during_lifetime(self.core, self.id, self.initial, cx)
    }

    fn withdrawn(&self) -> ControlError {
        ControlError::failed(format!(
            "your request for the {} window was withdrawn: you asked for another window",
            self.app
        ))
    }

    async fn read(&self, cx: &mut AsyncApp) -> Reading {
        let target = self.target;
        let check_activity = self.held.is_none();
        off(cx, move || {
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
            Reading {
                bundle,
                hands,
                in_use,
                pressed,
            }
        })
        .await
    }

    fn subject(&self, c: &Core, reading: &Reading) -> autonomy::Subject {
        autonomy::Subject {
            protected: c.autonomy.protected(reading.bundle.as_deref()),
            kept: c.autonomy.kept.contains(self.target.window_id),
            in_use: if self.held.is_none() {
                transit_in_use(c, self.target.window_id).unwrap_or(reading.in_use)
            } else {
                false
            },
            pressed: reading.pressed,
        }
    }

    /// The hands as they are now: `unrestricted` is re-read.
    fn live_hands(reading: &Reading) -> agent_screen_model::user_activity::Hands {
        let mut hands = reading.hands;
        hands.unrestricted = crate::autonomy::unrestricted();
        hands
    }

    /// Withdraw this display's own card of `request`; whether it was.
    fn withdraw(
        &self,
        c: &mut Core,
        cx: &mut gpui::Context<Core>,
        request: agent_screen_model::request::RequestId,
    ) -> bool {
        let withdrew = self
            .initial
            .is_some_and(|(_, lt)| c.displays.withdraw_window_in_lifetime(self.id, lt, request));
        if withdrew {
            c.window_notes.remove(&self.id);
            cx.notify();
        }
        withdrew
    }

    /// Opens the card, or says the mode already settles the request.
    fn open(
        &self,
        c: &mut Core,
        cx: &mut gpui::Context<Core>,
        reading: &Reading,
        named: NamedWindow,
    ) -> Result<Open, ControlError> {
        let (id, initial, app) = (self.id, self.initial, &self.app);
        if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
            return Err(ended_during_lifetime_in(c, id, initial));
        }
        if !c.is_current_window_request(id, self.seq) {
            return Err(self.withdrawn());
        }
        let mut watch_unlock = false;
        if self.live_held {
            if !c.autonomy.protected(reading.bundle.as_deref()) {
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
            let live_hands = Self::live_hands(reading);
            let subject = self.subject(c, reading);
            match autonomy::decide(live_mode, self.crossing, subject, &live_hands) {
                autonomy::Decision::Go => {
                    c.window_notes.remove(&id);
                    cx.notify();
                    return Ok(Open::Go);
                }
                autonomy::Decision::WaitWindow if self.held.is_none() => {
                    c.window_notes.remove(&id);
                    cx.notify();
                    return Ok(Open::WaitInAuto);
                }
                _ => {
                    let note = card_note(live_mode, self.crossing, subject, &live_hands, app);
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
            .request_window(id, named, self.held.clone())
            .ok_or_else(|| ended_during_lifetime_in(c, id, initial))?;
        cx.notify();
        Ok(Open::Card(request, answer, watch, watch_unlock))
    }

    /// Waits for the user's answer, the timeout, or a change of mode that
    /// settles the request without them.
    async fn wait(
        &self,
        cx: &mut AsyncApp,
        request: agent_screen_model::request::RequestId,
        answer: futures::channel::oneshot::Receiver<Resolution>,
        mode_watch: futures::channel::oneshot::Receiver<()>,
        mut watch_unlock: bool,
    ) -> Result<Waited, ControlError> {
        let mut answer = answer.fuse();
        let mut mode_watch = mode_watch.fuse();
        let mut mode_watch_closed = false;
        loop {
            let now = Instant::now();
            let poll_due = watch_unlock.then(|| {
                now + Duration::from_millis(agent_screen_model::user_activity::WAITING_SAMPLE_MS)
            });
            let poll_at = poll_due.filter(|p| *p < self.until);
            let next_wake = poll_at.unwrap_or(self.until);
            let is_poll = poll_at.is_some();
            let timer = cx
                .background_executor()
                .timer(next_wake.saturating_duration_since(now));
            let event = if mode_watch_closed {
                futures::select_biased! {
                    res = answer => WaitEvent::Answered(res.unwrap_or(Resolution::Ended)),
                    () = FutureExt::fuse(timer) => if is_poll { WaitEvent::PollUnlock } else { WaitEvent::Timeout },
                }
            } else {
                futures::select_biased! {
                    res = answer => WaitEvent::Answered(res.unwrap_or(Resolution::Ended)),
                    woken = mode_watch => WaitEvent::ModeChanged(woken.is_ok()),
                    () = FutureExt::fuse(timer) => if is_poll { WaitEvent::PollUnlock } else { WaitEvent::Timeout },
                }
            };
            match event {
                WaitEvent::Answered(res) => return Ok(Waited::Resolved(res)),
                WaitEvent::Timeout => {
                    let timed_out = self.core.update(cx, |c, cx| {
                        let timed_out = self.initial.is_some_and(|(_, lifetime)| {
                            c.displays
                                .time_out_window_in_lifetime(self.id, lifetime, request)
                        });
                        if timed_out {
                            cx.notify();
                        }
                        timed_out
                    });
                    // An answer that came with the timer stands.
                    let resolution = if timed_out {
                        Resolution::TimedOut
                    } else {
                        answer.await.unwrap_or(Resolution::Ended)
                    };
                    return Ok(Waited::Resolved(resolution));
                }
                WaitEvent::ModeChanged(false) => mode_watch_closed = true,
                WaitEvent::ModeChanged(true) | WaitEvent::PollUnlock => {
                    if matches!(event, WaitEvent::ModeChanged(true)) {
                        // Re-arm before awaiting off-thread reads so back-to-back
                        // toggles are never missed.
                        mode_watch = self.core.update(cx, |c, _| c.watch_autonomy()).fuse();
                    }
                    match self.on_wake(cx, request).await? {
                        Wake::Early(asked) => return Ok(Waited::Early(asked)),
                        Wake::Watch(locked) => watch_unlock = locked,
                        Wake::Unchanged => {}
                    }
                }
            }
        }
    }

    /// The mode changed or the screen may have unlocked: does the card
    /// still stand?
    async fn on_wake(
        &self,
        cx: &mut AsyncApp,
        request: agent_screen_model::request::RequestId,
    ) -> Result<Wake, ControlError> {
        let reading = self.read(cx).await;
        if self.live_held {
            // A Protected App card naming a live holder becomes
            // eligible for Window Turn as soon as `No restrictions`
            // turns on (#414).
            let withdrew = self.core.update(cx, |c, cx| {
                !c.autonomy.protected(reading.bundle.as_deref()) && self.withdraw(c, cx, request)
            });
            return Ok(if withdrew {
                Wake::Early(Asked::TakeTurn {
                    remaining: self.remaining(),
                })
            } else {
                Wake::Unchanged
            });
        }
        // Re-evaluate mode and `unrestricted` synchronously in the
        // same update that withdraws the card, so rapid toggles
        // (e.g. Ask -> YOLO -> Ask during the background read) never
        // withdraw the card under stale authority (#414).
        let action = self
            .core
            .update(cx, |c, cx| self.wake_action(c, cx, &reading, request));
        match action {
            WakeAction::Go => Ok(Wake::Early(
                after_mode_grant(
                    self.core,
                    self.id,
                    self.initial,
                    self.target,
                    &self.app,
                    self.seq,
                    self.until,
                    cx,
                )
                .await?,
            )),
            WakeAction::WaitInAuto => Ok(Wake::Early(Asked::WaitInAuto {
                remaining: self.remaining(),
            })),
            WakeAction::KeepCard(still_locked) => Ok(Wake::Watch(still_locked)),
        }
    }

    fn wake_action(
        &self,
        c: &mut Core,
        cx: &mut gpui::Context<Core>,
        reading: &Reading,
        request: agent_screen_model::request::RequestId,
    ) -> WakeAction {
        let live_mode = crate::autonomy::mode();
        let live_hands = Self::live_hands(reading);
        let subject = self.subject(c, reading);
        let decision = autonomy::decide(live_mode, self.crossing, subject, &live_hands);
        if decision == autonomy::Decision::Go {
            return if self.withdraw(c, cx, request) {
                WakeAction::Go
            } else {
                WakeAction::KeepCard(false)
            };
        }
        if decision == autonomy::Decision::WaitWindow && self.held.is_none() {
            return if self.withdraw(c, cx, request) {
                WakeAction::WaitInAuto
            } else {
                WakeAction::KeepCard(false)
            };
        }
        let note = card_note(live_mode, self.crossing, subject, &live_hands, &self.app);
        let still_locked = note == Some(crate::autonomy::CardNote::ScreenLocked);
        let still_ours = self.initial.is_some_and(|(_, lt)| {
            c.displays.get(self.id).is_some_and(|d| {
                d.lifetime == lt
                    && d.requests
                        .get(agent_screen_model::request::Kind::Window)
                        .map(|r| r.id)
                        == Some(request)
            })
        });
        if still_ours {
            match note {
                Some(n) => c.window_notes.insert(self.id, n),
                None => c.window_notes.remove(&self.id),
            };
            cx.notify();
        }
        WakeAction::KeepCard(still_ours && still_locked)
    }

    /// Records the user's Keep for the window, unless a newer request
    /// replaced this one.
    fn keep(&self, cx: &mut AsyncApp) {
        self.core.update(cx, |c, _| {
            if c.is_current_window_request(self.id, self.seq) {
                c.autonomy.keep(self.target.window_id);
            }
        });
    }

    /// What the answer means: `Some` ends the request, `None` goes on to
    /// wait for the handover to land.
    async fn after_resolution(
        &self,
        resolution: Resolution,
        cx: &mut AsyncApp,
    ) -> Result<Option<Asked>, ControlError> {
        let (core, id, initial, target, app, seq) = (
            self.core,
            self.id,
            self.initial,
            self.target,
            self.app.as_str(),
            self.seq,
        );
        match (resolution, &self.held) {
            (Resolution::HandedOver(_), Some(held)) => {
                after_hand_over(core, id, initial, target, app, Some(held), seq, cx)
                    .await
                    .map(Some)
            }
            // The user's window, which another session took while they decided.
            (Resolution::Claimed, _) => {
                after_hand_over(core, id, initial, target, app, None, seq, cx)
                    .await
                    .map(Some)
            }
            (Resolution::HandedOver(_), None) => Ok(None),
            (Resolution::Declined, Some(held)) => {
                // A Review Display's window is the user's to keep: no mode
                // takes it on a repeat (ADR 0025). `Core::answer` also records
                // Keep synchronously; guard this fallback with `seq` (#414).
                if held.place == held::Place::Review {
                    self.keep(cx);
                }
                Err(ControlError::failed(held::declined_message(app, held)))
            }
            (Resolution::Declined, None) => {
                // Keep: no Autonomy Mode takes it again (ADR 0025).
                self.keep(cx);
                Err(ControlError::failed(format!(
                    "the user declined to hand over the {app} window; it stays theirs. Work without it, or launch the app yourself with launch_app"
                )))
            }
            (Resolution::TimedOut, _) => {
                let (mode, subject, hands) =
                    window_autonomy_state(core, target, self.held.is_none(), cx).await;
                let reason = if self.held.is_some()
                    && !self.review_held
                    && subject.protected
                    && !hands.unrestricted
                {
                    Some(autonomy::AskReason::ProtectedApp)
                } else {
                    autonomy::ask_reason(mode, self.crossing, subject, &hands)
                };
                Err(ControlError::failed(held::timed_out_message_with(
                    app,
                    self.seconds,
                    self.held.as_ref(),
                    mode,
                    reason,
                )))
            }
            (Resolution::Replaced, _) => Err(self.withdrawn()),
            _ => Err(self.ended(cx)),
        }
    }

    /// The Handover moves the window off the main thread; wait until it is
    /// on the display.
    async fn await_handover(&self, cx: &mut AsyncApp) -> Result<Asked, ControlError> {
        let (id, target, app) = (self.id, self.target, &self.app);
        for _ in 0..30 {
            if !self.same_live(cx) {
                return Err(self.ended(cx));
            }
            if self
                .core
                .read_with(cx, |c, _| c.displays.owned_elsewhere(id, target))
            {
                return Err(ControlError::failed(format!(
                    "another session took the {app} window before the handover completed; call place_window again to request it from that session"
                )));
            }
            let there = off(cx, move || {
                windows::on_display(id).iter().any(|w| w.target == target)
            })
            .await;
            if !self.same_live(cx) {
                return Err(self.ended(cx));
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
        if !self.same_live(cx) {
            return Err(self.ended(cx));
        }
        Err(ControlError::failed(format!(
            "the user handed over the {app} window, but it didn't reach the display"
        )))
    }
}

/// One Window Request, and what came of the user's answer.
#[expect(
    clippy::too_many_arguments,
    reason = "window approval prompt threads display, session, window, and card inputs"
)]
pub(in crate::control::agent) async fn ask_window(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Initial,
    window: windows::Window,
    held: Option<Held>,
    seq: u64,
    timeout: Option<f64>,
    cx: &mut AsyncApp,
) -> Result<Asked, ControlError> {
    let target = window.target;
    let named = NamedWindow {
        target,
        app: window.app.clone(),
        title: window.title,
    };
    let initial = initial
        .or_else(|| core.read_with(cx, |c, _| c.displays.get(id).map(|d| (d.kind, d.lifetime))));
    let seconds = timeout.unwrap_or(120.0).clamp(1.0, 600.0);
    let review_held = held
        .as_ref()
        .is_some_and(|h| h.place == held::Place::Review);
    let ask = Ask {
        core,
        id,
        initial,
        target,
        app: window.app,
        live_held: held.is_some() && !review_held,
        crossing: if review_held {
            autonomy::Crossing::ReviewWindow
        } else {
            autonomy::Crossing::UserWindow
        },
        held,
        seq,
        seconds,
        until: Instant::now() + Duration::from_secs_f64(seconds),
        review_held,
    };
    let reading = ask.read(cx).await;
    let opened = core.update(cx, |c, cx| ask.open(c, cx, &reading, named))?;
    let (request, answer, mode_watch, watch_unlock) = match opened {
        Open::TakeTurn => {
            return Ok(Asked::TakeTurn {
                remaining: ask.remaining(),
            });
        }
        Open::Go => {
            return after_mode_grant(core, id, initial, target, &ask.app, seq, ask.until, cx).await;
        }
        Open::WaitInAuto => {
            return Ok(Asked::WaitInAuto {
                remaining: ask.remaining(),
            });
        }
        Open::Card(request, answer, mode_watch, watch_unlock) => {
            (request, answer, mode_watch, watch_unlock)
        }
    };
    let resolution = match ask
        .wait(cx, request, answer, mode_watch, watch_unlock)
        .await?
    {
        Waited::Resolved(resolution) => resolution,
        Waited::Early(asked) => return Ok(asked),
    };
    if let Some(asked) = ask.after_resolution(resolution, cx).await? {
        return Ok(asked);
    }
    ask.await_handover(cx).await
}
